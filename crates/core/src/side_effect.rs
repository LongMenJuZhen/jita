//! 外部副作用拦截与重做（文档 02「怎么拦住外部操作」/「外部副作用与重做」）。
//!
//! 容器里的 `git` / `gh` 被换成薄包装（`assets/*-wrapper.js`），遇到 push、
//! 建 PR、发评论这类外部子命令时，先经 **unix socket** 问 harnessd：
//!   1. 校验租约（epoch 匹配、仍是 driver；可选要求热备确认）；
//!   2. 在会话日志里提交一条**意图记录**（幂等键 + 命令）；
//!   3. 包装执行真实命令（远端副作用发生）；
//!   4. 提交一条**完成记录**。
//!
//! 恢复时只有意图、没有完成记录的调用按类别处理：
//!   - `ExternalVerifiable`：先去远端按幂等键核对；做过就补完成记录、绝不重做，
//!     没做过才重做一次；
//!   - `ExternalUnverifiable`：不自动重做，写一条 ClientInstruction 并通知客户端
//!     让人确认（浏览器操作同理）；
//!   - `Internal`：直接重做（由 run_m0 处理）。
//!
//! 「先记下要做什么，再去做」的顺序保证：无论 kill -9 落在哪一步，
//! 替补后都不会重复 push / 重复发消息。

use anyhow::{Context, Result, bail};
use jita_protocol::{Notification, NotificationKind};
use jita_protocol::{Epoch, Record, RecordKind, Seq, SideEffectClass};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::recovery::{RedoDecision, decide};
use crate::session_log::SessionLog;

// ---------------------------------------------------------------- 协议

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum GateRequest {
    /// 包装在执行外部命令前询问：校验租约 + 写意图记录
    Begin {
        intent_key: String,
        command: String,
        class: SideEffectClass,
        idempotency_key: String,
        lease_epoch: Epoch,
    },
    /// 命令执行成功后写完成记录
    Complete { intent_key: String, result: Value },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GateReply {
    pub ok: bool,
    pub seq: Option<Seq>,
    pub error: Option<String>,
}

impl GateReply {
    fn ok(seq: Seq) -> Self {
        Self { ok: true, seq: Some(seq), error: None }
    }
    fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, seq: None, error: Some(msg.into()) }
    }
}

/// 当前 driver 视角的租约状态（文档 02「两道保险」+「副本确认」）。
#[derive(Clone, Debug)]
pub struct LeaseView {
    pub epoch: Epoch,
    pub is_driver: bool,
    /// 至少一个热备已确认收到当前 seq
    pub replica_acked: bool,
}

impl LeaseView {
    pub fn new(epoch: Epoch) -> Self {
        Self { epoch, is_driver: true, replica_acked: true }
    }
}

// ---------------------------------------------------------------- gate 服务端

/// 监听 unix socket 的 harnessd 侧闸门，持有唯一的会话日志写者。
pub struct SideEffectGate {
    pub socket_path: PathBuf,
    pub session_id: String,
    pub log: Arc<Mutex<SessionLog>>,
    pub lease: Arc<Mutex<LeaseView>>,
    /// 执行外部副作用前是否要求至少一个热备确认（文档 02）
    pub require_replica_ack: bool,
}

pub struct GateServer {
    pub socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for GateServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl SideEffectGate {
    pub fn spawn(self) -> Result<GateServer> {
        if let Some(parent) = self.socket_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(&self.socket_path);
        let listener = UnixListener::bind(&self.socket_path)?;
        listener.set_nonblocking(true)?;
        let gate = Arc::new(self);
        let stop = Arc::new(AtomicBool::new(false));
        let socket_path = gate.socket_path.clone();
        let handle = thread::spawn({
            let gate = gate.clone();
            let stop = stop.clone();
            move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = gate.serve_one(stream);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            }
        });
        Ok(GateServer { socket_path, stop, handle: Some(handle) })
    }

    fn serve_one(&self, stream: UnixStream) -> Result<()> {
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let request: GateRequest = serde_json::from_str(line.trim())
            .context("解析包装请求")?;
        let reply = self.handle(request);
        let mut out = serde_json::to_string(&reply)?;
        out.push('\n');
        (&stream).write_all(out.as_bytes())?;
        Ok(())
    }

    fn handle(&self, request: GateRequest) -> GateReply {
        match request {
            GateRequest::Begin {
                intent_key,
                command,
                class,
                idempotency_key,
                lease_epoch,
            } => {
                // 1) 租约校验：无效就报错（文档 02「阻塞等待，或者报错」）
                {
                    let lease = self.lease.lock().unwrap();
                    if !lease.is_driver || lease.epoch != lease_epoch {
                        return GateReply::err(format!(
                            "租约无效：期望 epoch {} 且仍是 driver", lease.epoch
                        ));
                    }
                    if self.require_replica_ack && !lease.replica_acked {
                        return GateReply::err("没有热备确认当前 seq，拒绝执行外部副作用");
                    }
                }
                // 2) 写意图记录（幂等键 + 命令）
                let mut log = self.log.lock().unwrap();
                match log.append(
                    RecordKind::ToolIntent,
                    json!({
                        "command": command,
                        "idempotency_key": idempotency_key,
                        "class": class,
                    }),
                    |r| {
                        r.intent_key = Some(intent_key.clone());
                        r.side_effect = Some(class);
                    },
                ) {
                    Ok(record) => GateReply::ok(record.seq),
                    Err(e) => GateReply::err(format!("写意图记录失败: {e}")),
                }
            }
            GateRequest::Complete { intent_key, result } => {
                // 4) 写完成记录
                let mut log = self.log.lock().unwrap();
                match log.append(RecordKind::ToolResult, json!({ "result": result }), |r| {
                    r.intent_key = Some(intent_key.clone());
                }) {
                    Ok(record) => GateReply::ok(record.seq),
                    Err(e) => GateReply::err(format!("写完成记录失败: {e}")),
                }
            }
        }
    }
}

// ---------------------------------------------------------------- 包装客户端

/// 容器内 git/gh 薄包装使用的客户端（真实 unix socket 通信）。
pub struct GateClient {
    pub socket_path: PathBuf,
}

impl GateClient {
    pub fn new(socket_path: &Path) -> Self {
        Self { socket_path: socket_path.to_owned() }
    }

    /// 原始请求：返回 gate 的回复（含拒绝），供验收检查拒绝原因。
    pub fn request_raw(&self, request: &GateRequest) -> Result<GateReply> {
        let stream = UnixStream::connect(&self.socket_path)
            .with_context(|| format!("连接 gate {}", self.socket_path.display()))?;
        let mut line = serde_json::to_string(request)?;
        line.push('\n');
        (&stream).write_all(line.as_bytes())?;
        let mut reader = BufReader::new(&stream);
        let mut response = String::new();
        reader.read_line(&mut response)?;
        Ok(serde_json::from_str(response.trim())?)
    }

    pub fn request(&self, request: &GateRequest) -> Result<GateReply> {
        let reply = self.request_raw(request)?;
        if !reply.ok {
            bail!("gate 拒绝: {}", reply.error.unwrap_or_default());
        }
        Ok(reply)
    }

    pub fn begin(
        &self,
        intent_key: &str,
        command: &str,
        class: SideEffectClass,
        idempotency_key: &str,
        lease_epoch: Epoch,
    ) -> Result<Seq> {
        self.request(&GateRequest::Begin {
            intent_key: intent_key.to_owned(),
            command: command.to_owned(),
            class,
            idempotency_key: idempotency_key.to_owned(),
            lease_epoch,
        })?
        .seq
        .context("gate 未返回 seq")
    }

    pub fn complete(&self, intent_key: &str, result: Value) -> Result<Seq> {
        self.request(&GateRequest::Complete {
            intent_key: intent_key.to_owned(),
            result,
        })?
        .seq
        .context("gate 未返回 seq")
    }
}

// ---------------------------------------------------------------- 远端状态

/// 模拟可核对的远端：push / PR / 评论是否已经在远端存在。
/// 每行一个幂等键，恢复时按它查重（文档 02「评论里带隐藏的幂等键」）。
#[derive(Clone, Debug)]
pub struct RemoteState {
    pub path: PathBuf,
}

impl RemoteState {
    pub fn for_dir(dir: &Path) -> Self {
        Self { path: dir.join("remote.log") }
    }

    pub fn execute(&self, op: &str, idempotency_key: &str) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        // 文档 02：一次 write_all 写完整行（O_APPEND 单次写原子），避免
        // `writeln!`(write_fmt 多次 write) 在进程被 SIGKILL 时留下半行残缺帧。
        let line = format!("{}\n", json!({"op": op, "idempotency_key": idempotency_key}));
        file.write_all(line.as_bytes())?;
        file.sync_all()?;
        Ok(())
    }

    /// 逐行读 remote.log；损坏/半行的帧（SIGKILL 留下的未完成写入）跳过，
    /// 对齐 `SessionLog` 的残缺帧容错——只有完整 JSON 才算「副作用已发生」。
    fn entries(&self) -> Result<Vec<Value>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for line in BufReader::new(File::open(&self.path)?).lines() {
            let line = line?;
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                out.push(value);
            }
        }
        Ok(out)
    }

    pub fn already_done(&self, idempotency_key: &str) -> Result<bool> {
        Ok(self.entries()?.iter().any(|value| {
            value.get("idempotency_key").and_then(Value::as_str) == Some(idempotency_key)
        }))
    }

    /// 每个幂等键出现的次数：验收「不重复 push / 不重复发消息」；损坏行跳过。
    pub fn counts(&self) -> Result<BTreeMap<String, usize>> {
        let mut counts = BTreeMap::new();
        for value in self.entries()? {
            if let Some(key) = value.get("idempotency_key").and_then(Value::as_str) {
                *counts.entry(key.to_owned()).or_default() += 1;
            }
        }
        Ok(counts)
    }
}

// ---------------------------------------------------------------- 恢复规则

pub enum ExternalOutcome {
    /// 远端核对发现已经做过：补完成记录，绝不重做
    VerifiedAlreadyDone,
    /// 远端没有：最多重做一次
    RedoneOnce,
    /// 不可核对：不自动重做，等客户端/人确认
    AwaitingUser(Notification),
}

impl ExternalOutcome {
    pub fn notification(&self) -> Option<&Notification> {
        match self {
            ExternalOutcome::AwaitingUser(n) => Some(n),
            _ => None,
        }
    }
}

/// 接管时处理一条只有意图、没有完成记录的外部调用。
pub fn recover_external(
    log: &mut SessionLog,
    intent: &Record,
    remote: &RemoteState,
    session_id: &str,
) -> Result<ExternalOutcome> {
    let intent_key = intent
        .intent_key
        .clone()
        .context("外部意图记录缺少 intent_key")?;
    let idempotency_key = intent
        .payload
        .get("idempotency_key")
        .and_then(Value::as_str)
        .unwrap_or(&intent_key)
        .to_owned();
    let command = intent
        .payload
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    match decide(intent) {
        RedoDecision::VerifyRemote => {
            if remote.already_done(&idempotency_key)? {
                // 已在远端：只补完成标记，绝不重复 push / 建 PR / 发评论
                log.append(
                    RecordKind::ToolResult,
                    json!({"result": "verified_already_done", "idempotency_key": idempotency_key}),
                    |r| r.intent_key = Some(intent_key.clone()),
                )?;
                Ok(ExternalOutcome::VerifiedAlreadyDone)
            } else {
                // 没做过才重做一次（最多一次）
                remote.execute("redo", &idempotency_key)?;
                log.append(
                    RecordKind::ToolResult,
                    json!({"result": "redone_once", "idempotency_key": idempotency_key}),
                    |r| r.intent_key = Some(intent_key.clone()),
                )?;
                Ok(ExternalOutcome::RedoneOnce)
            }
        }
        RedoDecision::AskUser => {
            // 不自动重做：写一条待确认指令并通知客户端
            let notification = Notification {
                session_id: session_id.to_owned(),
                kind: NotificationKind::ApprovalNeeded,
            };
            log.append(
                RecordKind::ClientInstruction,
                json!({
                    "type": "await_user",
                    "intent_key": intent_key,
                    "command": command,
                    "hint": "外部不可核对操作未自动重做，请人工确认；浏览器操作先看页面再决定",
                    "notification": notification.body(),
                }),
                |r| r.intent_key = Some(intent_key.clone()),
            )?;
            Ok(ExternalOutcome::AwaitingUser(notification))
        }
        RedoDecision::Redo => bail!("内部操作不走外部恢复路径: {intent_key}"),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// 远端核对发现已经做过：补完成标记，未重做
    pub verified_done: usize,
    /// 远端没有：最多重做一次
    pub redone_once: usize,
    /// 不可核对：未自动重做，已通知客户端
    pub awaiting_user: usize,
    /// 内部待重做（由 run_m0 的 redo_one 处理）
    pub internal_pending: usize,
}

/// 接管时集中处理所有只有意图、没有完成记录的调用（验收与独立入口共用）。
/// 已处理过的（ToolResult / ClientInstruction）不会再进入 pending，所以
/// 反复重启也不会重复重做、重复通知。
pub fn recover_all(
    log: &mut SessionLog,
    dir: &Path,
    session_id: &str,
) -> Result<RecoveryReport> {
    let records = log.records().to_vec();
    let plan = crate::recovery::plan(&records)?;
    let remote = RemoteState::for_dir(dir);
    let mut report = RecoveryReport::default();
    for intent in &plan.pending {
        match decide(intent) {
            RedoDecision::Redo => report.internal_pending += 1,
            RedoDecision::VerifyRemote | RedoDecision::AskUser => {
                match recover_external(log, intent, &remote, session_id)? {
                    ExternalOutcome::VerifiedAlreadyDone => report.verified_done += 1,
                    ExternalOutcome::RedoneOnce => report.redone_once += 1,
                    ExternalOutcome::AwaitingUser(n) => {
                        append_notification(dir, &n)?;
                        report.awaiting_user += 1;
                    }
                }
            }
        }
    }
    Ok(report)
}

/// 通知落地到会话目录，供 M5 客户端消费（正文只写事件类型，不带会话内容）。
pub fn append_notification(dir: &Path, notification: &Notification) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("notifications.jsonl"))?;
    writeln!(
        file,
        "{}",
        json!({
            "session_id": notification.session_id,
            "kind": format!("{:?}", notification.kind),
            "body": notification.body(),
        })
    )?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_log_skips_torn_frames_from_killed_writers() {
        let root = std::env::temp_dir().join(format!("jita-remote-torn-{}", std::process::id()));
        let remote = RemoteState { path: root.join("remote.log") };
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // 一行完整 + 一行被 SIGKILL 打断的半行 + 一行完整
        std::fs::write(
            &remote.path,
            "{\"op\":\"push\",\"idempotency_key\":\"ok1\"}\n{\"op\":\"push\",\"idempotency\n{\"op\":\"redo\",\"idempotency_key\":\"ok2\"}\n",
        )
        .unwrap();
        let counts = remote.counts().unwrap();
        assert_eq!(counts.get("ok1"), Some(&1), "完整行应计数：{counts:?}");
        assert_eq!(counts.get("ok2"), Some(&1), "完整行应计数：{counts:?}");
        assert_eq!(counts.len(), 2, "半行不应产生条目：{counts:?}");
        assert!(remote.already_done("ok1").unwrap());
        assert!(!remote.already_done("ok1-half").unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remote_idempotency_lookup() {
        let root = std::env::temp_dir().join(format!("jita-remote-{}", std::process::id()));
        let remote = RemoteState { path: root.join("remote.log") };
        let _ = std::fs::remove_dir_all(&root);
        assert!(!remote.already_done("push:abc").unwrap());
        remote.execute("push", "push:abc").unwrap();
        assert!(remote.already_done("push:abc").unwrap());
        assert_eq!(remote.counts().unwrap()["push:abc"], 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}
