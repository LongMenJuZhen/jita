//! 唯一的操作执行器（文档 00 第三节、文档 05）。
//!
//! GUI、daemon、`jita op`、MCP 都只构造 `OperationRequest`，执行语义集中在这里。
//! 先过 `may_perform`，再按 `request_id` 去重，最后才产生副作用；执行过的结果
//! 追加写入会话目录的 `ops.jsonl`，跨进程重启仍然有效。
//!
//! 可靠性约定：
//! - 所有等待都有截止时间，超时返回结构化 `OpError::Timeout`；
//! - 同一会话同时最多一个回合；已有回合时 `SendMessage` 返回 `Invalid`，不排队；
//! - `StopTurn` 先发 SIGINT，15 秒内不退出才 SIGKILL，并在日志里记录是否优雅；
//! - 会话日志是唯一真相：执行器只在没有子进程写日志时追加记录。

use anyhow::Result;
use jita_agent::permission::{
    self, PermissionEffect, PermissionGate, PermissionRequest, PermissionRule, Reply,
};
use jita_core::log_path;
use jita_core::session_log::{self, SessionLog};
use jita_protocol::ops::{
    Actor, Decision, Event, NodeSummary, OpError, OpOutput, Operation, OperationRequest,
    OperationResult, SessionDetail, SessionSummary, WaitCondition, may_perform,
};
use jita_protocol::{Record, RecordKind, Seq};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::LOCAL_NODE;

/// `WaitFor` 的内部检查间隔；对调用方仍是一次阻塞调用，不需要轮询。
const WAIT_POLL: Duration = Duration::from_millis(50);
const MAX_SLUG_ASCII: usize = 24;

/// GUI 显式传入的运行参数；MCP / daemon 使用 [`SendOptions::default`]。
#[derive(Clone, Debug)]
pub struct SendOptions {
    pub steps: usize,
    pub step_delay_ms: u64,
    pub provider: bool,
    pub agent: Option<String>,
    pub model_override: Option<String>,
    pub checkpoints: bool,
    pub container: bool,
    pub browser: bool,
}

/// 等待人处理的事件类型。`Permission` 可以经 `Decide` 批准/拒绝；
/// `NeedsHuman` 是无人值守时跳过的操作，只提示人查看，不能伪造批准记录。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingKind {
    Permission,
    NeedsHuman,
}

/// GUI 后台事件等待的结果。
///
/// 不能把超时和错误都折成 `false`：日志暂时读不到时，等待会立刻返回，
/// 订阅循环若无差别刷新就会变成忙等。错误与超时必须分开。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    /// 等到了新记录。
    Changed,
    /// 到截止时间仍没有新记录。
    TimedOut,
    /// 条件本身失败（会话不存在、日志读失败等）。
    Failed,
}

/// GUI 侧栏使用的待人工项，全部来自会话日志，不另存界面状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingHuman {
    pub session_id: String,
    pub seq: Seq,
    /// 只有 `Permission` 一定可交给 `Decide`；`NeedsHuman` 为 `None`。
    pub intent_key: Option<String>,
    pub action: String,
    pub resources: Vec<String>,
    pub message: String,
    pub kind: PendingKind,
}

impl Default for SendOptions {
    fn default() -> Self {
        Self {
            steps: 4,
            step_delay_ms: 0,
            provider: false,
            agent: None,
            model_override: None,
            checkpoints: false,
            container: false,
            browser: false,
        }
    }
}

/// 进程内一次 request_id 的执行槽：后来的同 id 请求等首次结果，不重复执行。
struct RequestSlot {
    state: Mutex<Option<OperationResult>>,
    cv: Condvar,
}

impl RequestSlot {
    fn running() -> Self {
        Self {
            state: Mutex::new(None),
            cv: Condvar::new(),
        }
    }

    fn wait(&self) -> OperationResult {
        let mut guard = lock(&self.state);
        loop {
            if let Some(result) = guard.as_ref() {
                return result.clone();
            }
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn complete(&self, result: OperationResult) {
        let mut guard = lock(&self.state);
        if guard.is_none() {
            *guard = Some(result);
            self.cv.notify_all();
        }
    }
}

#[derive(Default)]
struct ExecState {
    requests: HashMap<String, Arc<RequestSlot>>,
    /// 正在跑回合的子进程；同一会话最多一个。
    running: HashMap<String, Child>,
    /// 已收到停止请求、正在等子进程退出的会话；期间拒绝新回合。
    stopping: HashSet<String>,
}

/// 唯一的操作执行器。
pub struct OpExecutor {
    dir: PathBuf,
    ops_log: PathBuf,
    log_file: Mutex<Option<File>>,
    state: Mutex<ExecState>,
}

impl OpExecutor {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let _ = std::fs::create_dir_all(&dir);
        let ops_log = dir.join("ops.jsonl");
        let requests = load_requests(&ops_log);
        let log_file = open_ops_log(&ops_log).ok();
        Self {
            dir,
            ops_log,
            log_file: Mutex::new(log_file),
            state: Mutex::new(ExecState {
                requests,
                ..Default::default()
            }),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 执行一条操作请求；同一 `request_id` 返回首次结果，绝不重复执行。
    pub fn execute(&self, request: OperationRequest) -> OperationResult {
        self.execute_with_options(request, &SendOptions::default())
    }

    /// GUI 用它传入步数 / provider 等运行参数；去重语义与 [`Self::execute`] 相同。
    pub fn execute_with_options(
        &self,
        request: OperationRequest,
        options: &SendOptions,
    ) -> OperationResult {
        // 空 request_id 不能当幂等键：先拒绝，保证任何副作用之前就失败。
        if request.request_id.trim().is_empty() {
            return invalid("request_id 不能为空");
        }
        // 权限判断在任何副作用之前；拒绝结果也按 request_id 持久化，
        // 这样同一幂等键跨重启仍返回首次拒绝。
        let gate = may_perform(&request.actor, &request.op);

        let (slot, first) = {
            let mut state = lock(&self.state);
            match state.requests.get(&request.request_id) {
                Some(existing) => (existing.clone(), false),
                None => {
                    let slot = Arc::new(RequestSlot::running());
                    state
                        .requests
                        .insert(request.request_id.clone(), slot.clone());
                    (slot, true)
                }
            }
        };
        if !first {
            return slot.wait();
        }

        // 执行线程 panic 时也要唤醒等待者，避免同 id 请求永久挂住。
        let mut guard = FinishGuard {
            slot: slot.clone(),
            result: None,
        };
        let mut result = match gate {
            Err(e) => OperationResult::Err(e),
            Ok(()) => self.run(&request, options),
        };
        if let Err(e) = self.persist(&request, &result) {
            // 没有幂等记录就无法保证重启后不重复执行。即使副作用已经发生，
            // 也必须把不确定性显式告诉调用方，不能用成功结果掩盖。
            result = invalid(format!(
                "操作可能已执行，但幂等记录写入 {} 失败：{e}；不要复用同一 request_id，\
                 请检查会话日志后换新 id 重试",
                self.ops_log.display()
            ));
        }
        guard.result = Some(result.clone());
        slot.complete(result.clone());
        result
    }

    fn run(&self, request: &OperationRequest, options: &SendOptions) -> OperationResult {
        match &request.op {
            Operation::CreateSession {
                title,
                workspace,
                parent,
                agent,
            } => self.create_session(&request.request_id, title, workspace, parent, agent),
            Operation::SendMessage { session_id, text } => self.send_message(
                &request.request_id,
                &request.actor,
                session_id,
                text,
                options,
            ),
            Operation::StopTurn { session_id } => self.stop_turn(&request.request_id, session_id),
            Operation::ListSessions => self.list_sessions(),
            Operation::GetSession { session_id } => self.get_session(session_id),
            Operation::ListNodes => self.list_nodes(),
            Operation::Decide {
                session_id,
                intent_key,
                decision,
            } => self.decide(&request.request_id, session_id, intent_key, *decision),
            Operation::HandOver { .. } => OperationResult::Err(OpError::Unreachable {
                what: "单机没有可交接的节点".into(),
            }),
            Operation::DiscardFork { session_id } => self.discard_fork(session_id),
            Operation::WaitFor {
                condition,
                timeout_ms,
            } => self.wait_for(condition, *timeout_ms),
        }
    }

    /// 丢弃分叉：只认 `<会话>-fork<seq>` 且原会话存在；正在跑回合时拒绝。
    /// 日志和工作区种子移到 `discarded/`，不直接删除，误操作还能找回。
    fn discard_fork(&self, session_id: &str) -> OperationResult {
        if let Err(e) = validate_session_id(session_id) {
            return OperationResult::Err(e);
        }
        let Some((base, _)) = jita_protocol::ops::fork_origin(session_id) else {
            return invalid(format!("{session_id} 不是分叉会话"));
        };
        if !log_path(&self.dir, base).exists() {
            return invalid(format!("{session_id} 的原会话 {base} 不存在，不按分叉处理"));
        }
        let log = log_path(&self.dir, session_id);
        if !log.exists() {
            return not_found(format!("分叉会话 {session_id} 不存在"));
        }
        if self.turn_running(session_id) {
            return invalid("该分叉会话有回合在跑，先停止再丢弃");
        }
        let trash = self.dir.join("discarded");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let target = trash.join(format!("{session_id}-{stamp}.hlog"));
        let moved = std::fs::create_dir_all(&trash).and_then(|()| std::fs::rename(&log, &target));
        if let Err(e) = moved {
            return invalid(format!("移动分叉日志失败: {e}"));
        }
        for ext in ["workspace", "draft"] {
            let side = self.dir.join(format!("{session_id}.{ext}"));
            if side.exists() {
                let _ = std::fs::rename(&side, trash.join(format!("{session_id}-{stamp}.{ext}")));
            }
        }
        OperationResult::Ok(OpOutput::ForkDiscarded {
            session_id: session_id.to_owned(),
            moved_to: target.display().to_string(),
        })
    }

    // ---------------------------------------------------------- 会话创建与查询

    fn create_session(
        &self,
        request_id: &str,
        title: &str,
        workspace: &str,
        parent: &Option<String>,
        agent: &Option<String>,
    ) -> OperationResult {
        let title = title.trim();
        if title.is_empty() {
            return invalid("会话标题不能为空");
        }
        if workspace.trim().is_empty() {
            return invalid("会话必须指定 workspace");
        }
        if let Some(parent_id) = parent {
            if let Err(e) = validate_session_id(parent_id) {
                return OperationResult::Err(e);
            }
            if !self.session_exists(parent_id) {
                return not_found(format!("父会话 {parent_id} 不存在"));
            }
        }
        let workspace_path = PathBuf::from(workspace);
        if let Err(e) = std::fs::create_dir_all(&workspace_path) {
            return invalid(format!("创建工作区失败: {e}"));
        }
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            return invalid(format!("创建会话目录失败: {e}"));
        }
        // 同名并发创建必须串行；`create_new` 进一步保证多个进程
        // （GUI / MCP / daemon）共用同一会话目录时不会抢占同一个 id。
        let _state = lock(&self.state);
        let (session_id, seed) = loop {
            let candidate = self.unique_session_id(title);
            let seed = self.dir.join(format!("{candidate}.workspace"));
            match OpenOptions::new().write(true).create_new(true).open(&seed) {
                Ok(mut file) => {
                    let text = workspace_path.display().to_string();
                    if let Err(e) = file
                        .write_all(text.as_bytes())
                        .and_then(|()| file.sync_all())
                    {
                        let _ = std::fs::remove_file(&seed);
                        return invalid(format!("写入工作区种子失败: {e}"));
                    }
                    break (candidate, seed);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return invalid(format!("写入工作区种子失败: {e}")),
            }
        };
        let payload = json!({
            "session_created": {
                "title": title,
                "workspace": workspace_path.display().to_string(),
                "parent": parent,
                "agent": agent,
            },
            "request_id": request_id,
        });
        let record = match self.append_record(
            &session_id,
            RecordKind::ClientInstruction,
            payload,
            parent.clone(),
        ) {
            Ok(r) => r,
            Err(e) => {
                // 日志没写成时不要留下一个只有种子文件的空会话。
                let _ = std::fs::remove_file(&seed);
                return invalid(format!("写入会话日志失败: {e}"));
            }
        };
        let summary = SessionSummary {
            session_id,
            title: title.to_owned(),
            workspace: workspace_path.display().to_string(),
            parent: parent.clone(),
            agent: agent.clone(),
            driver: Some(LOCAL_NODE.to_owned()),
            last_seq: record.seq + 1,
            epoch: record.epoch,
        };
        OperationResult::Ok(OpOutput::SessionCreated { session: summary })
    }

    fn list_sessions(&self) -> OperationResult {
        let sessions = self
            .session_ids()
            .into_iter()
            .filter_map(|id| self.session_summary(&id))
            .collect();
        OperationResult::Ok(OpOutput::Sessions { sessions })
    }

    fn get_session(&self, session_id: &str) -> OperationResult {
        if let Err(e) = validate_session_id(session_id) {
            return OperationResult::Err(e);
        }
        let Some(summary) = self.session_summary(session_id) else {
            return not_found(format!("会话 {session_id} 不存在"));
        };
        let children: Vec<String> = self
            .session_ids()
            .into_iter()
            .filter(|id| id != session_id)
            .filter(|id| {
                self.session_summary(id)
                    .is_some_and(|s| s.parent.as_deref() == Some(session_id))
            })
            .collect();
        OperationResult::Ok(OpOutput::Session {
            session: SessionDetail { summary, children },
        })
    }

    fn list_nodes(&self) -> OperationResult {
        let driver_for: Vec<String> = self
            .session_ids()
            .into_iter()
            .filter(|id| log_path(&self.dir, id).exists())
            .collect();
        OperationResult::Ok(OpOutput::Nodes {
            nodes: vec![NodeSummary {
                node_id: LOCAL_NODE.to_owned(),
                online: true,
                driver_for,
                replica_for: Vec::new(),
            }],
        })
    }

    /// 只读会话摘要。GUI 与 `ListSessions` 使用同一套标题/父会话解析，
    /// 但这里不经过 `execute`，因此不会把一个“查看”动作写进幂等日志。
    pub fn session_summaries(&self) -> Vec<SessionSummary> {
        self.session_ids()
            .into_iter()
            .filter_map(|id| self.session_summary(&id))
            .collect()
    }

    /// 所有会话里仍未决定的人工事项。顺序按会话 id、seq 稳定排序。
    pub fn pending_humans(&self) -> Vec<PendingHuman> {
        let mut out = Vec::new();
        for session_id in self.session_ids() {
            let path = log_path(&self.dir, &session_id);
            let Ok(rp) = session_log::replay(&path) else {
                continue;
            };
            out.extend(self.pending_humans_in(&session_id, &rp.records));
        }
        out
    }

    /// 单个会话里仍未决定的人工事项；GUI 时间线据此区分「待批准」与「已决定」。
    pub fn pending_humans_for(&self, session_id: &str) -> Vec<PendingHuman> {
        let path = log_path(&self.dir, session_id);
        let Ok(rp) = session_log::replay(&path) else {
            return Vec::new();
        };
        self.pending_humans_in(session_id, &rp.records)
    }

    /// 当前仍有子进程的会话（含正在等待退出的会话）。
    pub fn running_sessions(&self) -> Vec<String> {
        let mut state = lock(&self.state);
        remove_exited(&mut state);
        let mut ids: Vec<String> = state
            .running
            .keys()
            .chain(state.stopping.iter())
            .cloned()
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// 已收到 `StopTurn`、子在 15 秒宽限窗口里的会话。
    pub fn stopping_sessions(&self) -> Vec<String> {
        let state = lock(&self.state);
        let mut ids: Vec<String> = state.stopping.iter().cloned().collect();
        ids.sort();
        ids
    }

    /// 只读等待一个会话条件，不写 `ops.jsonl`、不占用 request_id。
    /// GUI 的事件订阅放在后台线程里调用，并据此区分刷新与退避。
    pub fn wait_for_event(&self, condition: &WaitCondition, timeout: Duration) -> WaitOutcome {
        match self.wait_for(condition, timeout.as_millis().min(u64::MAX as u128) as u64) {
            OperationResult::Ok(_) => WaitOutcome::Changed,
            OperationResult::Err(OpError::Timeout { .. }) => WaitOutcome::TimedOut,
            OperationResult::Err(_) => WaitOutcome::Failed,
        }
    }

    fn pending_humans_in(&self, session_id: &str, records: &[Record]) -> Vec<PendingHuman> {
        let mut out = Vec::new();
        for (index, record) in records.iter().enumerate() {
            if let Some(perm) = record.payload.get("permission") {
                let id = perm["id"].as_str().unwrap_or_default();
                let action = perm["action"].as_str().unwrap_or("*");
                let resources = string_array(&perm["resources"]);
                if permission_resolved(records, index, id, action, &resources) {
                    continue;
                }
                let intent_key = perm["intent_key"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| record.intent_key.as_deref())
                    .or_else(|| (!id.is_empty()).then_some(id))
                    .map(str::to_owned);
                out.push(PendingHuman {
                    session_id: session_id.to_owned(),
                    seq: record.seq,
                    intent_key,
                    action: action.to_owned(),
                    resources,
                    message: pending_message(perm, action, &string_array(&perm["resources"])),
                    kind: PendingKind::Permission,
                });
            }
            if let Some(nh) = record.payload.get("needs_human") {
                let action = nh["action"].as_str().unwrap_or("*");
                let resources = string_array(&nh["resources"]);
                if permission_resolved(records, index, "", action, &resources) {
                    continue;
                }
                let message = pending_message(nh, action, &resources);
                out.push(PendingHuman {
                    session_id: session_id.to_owned(),
                    seq: record.seq,
                    // needs_human 没有可持久化的权限 id，不能交给 Decide。
                    intent_key: None,
                    action: action.to_owned(),
                    resources: resources.clone(),
                    message,
                    kind: PendingKind::NeedsHuman,
                });
            }
        }
        out
    }

    // ---------------------------------------------------------------- SendMessage

    fn send_message(
        &self,
        request_id: &str,
        actor: &Actor,
        session_id: &str,
        text: &str,
        options: &SendOptions,
    ) -> OperationResult {
        if let Err(e) = validate_session_id(session_id) {
            return OperationResult::Err(e);
        }
        if text.trim().is_empty() {
            return invalid("消息不能为空");
        }
        if !self.session_exists(session_id) {
            return not_found(format!("会话 {session_id} 不存在"));
        }
        let workspace = self.workspace_for(session_id);
        if let Err(e) = std::fs::create_dir_all(&workspace) {
            return invalid(format!("创建工作区失败: {e}"));
        }
        let parent = self.session_parent(session_id);
        let agent = options
            .agent
            .clone()
            .or_else(|| self.session_agent(session_id));

        // 持有状态锁完成「检查有没有回合 → 写意图 → 起子进程 → 登记」，
        // 保证同一会话最多一个子进程，也避免与 StopTurn/Decide 交错写日志。
        let mut state = lock(&self.state);
        if state.stopping.contains(session_id) {
            return invalid("会话正在停止上一个回合，请稍后再发送");
        }
        if let Some(child) = state.running.get_mut(session_id) {
            match child.try_wait() {
                Ok(Some(_)) => {
                    state.running.remove(session_id);
                }
                _ => return invalid("该会话已有回合在跑；执行器不排队，请等回合结束后再发送"),
            }
        }
        // 多机：写用户消息之前先追平，否则新消息会落在过期副本上、被拆进分叉会话
        if let Err(e) = super::multi::catch_up_before_turn_blocking(&self.dir, session_id, &workspace) {
            eprintln!("jita: 追平 {session_id} 失败，在本地副本上继续: {e}");
        }
        let payload = json!({
            "client_instruction": "send_message",
            "request_id": request_id,
            "session_id": session_id,
            "text": text,
            "turn_started": true,
            "actor": actor,
        });
        if let Err(e) = self.append_record(
            session_id,
            RecordKind::ClientInstruction,
            payload,
            parent.clone(),
        ) {
            return invalid(format!("写入会话日志失败: {e}"));
        }
        // 先写用户消息再起子进程：GDK 只在日志里没有 UserMessage 时补 kickoff，
        // 这样续跑消息一定进入对话历史，而不是只留在子进程环境变量里。
        let message = match self.append_record(
            session_id,
            RecordKind::UserMessage,
            user_message_payload(text),
            parent.clone(),
        ) {
            Ok(record) => record,
            Err(e) => return invalid(format!("写入用户消息失败: {e}")),
        };
        let seq = message.seq;

        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return invalid(format!("找不到 jita 可执行文件: {e}")),
        };
        let mut cmd = Command::new(exe);
        cmd.arg("dev")
            .arg("agent-run")
            .arg("--session")
            .arg(session_id)
            .arg("--dir")
            .arg(&self.dir)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--steps")
            .arg(options.steps.to_string())
            .arg("--step-delay-ms")
            .arg(options.step_delay_ms.to_string())
            .env("JITA_PROVIDER_PROMPT", text)
            // 子进程绝不能继承 MCP 的 stdio：stdout 会污染 JSON-RPC，stdin 会抢输入。
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if options.provider {
            cmd.arg("--provider");
        }
        if options.checkpoints {
            cmd.arg("--checkpoints");
        }
        if options.container {
            cmd.arg("--container");
        }
        if options.browser {
            cmd.arg("--browser");
        }
        if let Some(agent) = agent.as_deref().filter(|a| !a.trim().is_empty()) {
            cmd.env("JITA_AGENT", agent);
        }
        if let Some(model) = options
            .model_override
            .as_deref()
            .filter(|m| !m.trim().is_empty())
        {
            cmd.env("JITA_PROVIDER_MODEL", model);
        }
        match cmd.spawn() {
            Ok(child) => {
                state.running.insert(session_id.to_owned(), child);
                drop(state);
                OperationResult::Ok(OpOutput::MessageAccepted {
                    session_id: session_id.to_owned(),
                    seq,
                })
            }
            Err(e) => {
                drop(state);
                let _ = self.append_record(
                    session_id,
                    RecordKind::ClientInstruction,
                    json!({
                        "turn_failed": {
                            "request_id": request_id,
                            "session_id": session_id,
                            "reason": format!("启动子进程失败: {e}"),
                        }
                    }),
                    parent,
                );
                invalid(format!("启动 agent 子进程失败: {e}"))
            }
        }
    }

    // ------------------------------------------------------------------ StopTurn

    fn stop_turn(&self, request_id: &str, session_id: &str) -> OperationResult {
        let stop_grace = Duration::from_secs(15);
        if let Err(e) = validate_session_id(session_id) {
            return OperationResult::Err(e);
        }
        if !self.session_exists(session_id) {
            return not_found(format!("会话 {session_id} 不存在"));
        }
        let mut state = lock(&self.state);
        if state.stopping.contains(session_id) {
            return OperationResult::Ok(OpOutput::TurnStopping {
                session_id: session_id.to_owned(),
                graceful: false,
                forced: false,
                had_active_turn: true,
            });
        }
        let Some(mut child) = state.running.remove(session_id) else {
            drop(state);
            // 幂等：没有活动回合时直接返回成功，但仍落一条结构化停止记录，
            // 让调用方能在会话日志里确认"停止"确实被处理过。
            let parent = self.session_parent(session_id);
            if let Err(e) = self.append_record(
                session_id,
                RecordKind::ClientInstruction,
                json!({
                    "turn_stopped": {
                        "request_id": request_id,
                        "session_id": session_id,
                        "graceful": false,
                        "forced": false,
                        "had_active_turn": false,
                    }
                }),
                parent,
            ) {
                eprintln!("jita ops: 记录停止结果失败: {e}");
            }
            return OperationResult::Ok(OpOutput::TurnStopping {
                session_id: session_id.to_owned(),
                graceful: false,
                forced: false,
                had_active_turn: false,
            });
        };
        state.stopping.insert(session_id.to_owned());
        drop(state);

        let pid = child.id();
        let signaled = send_sigint(pid);
        let deadline = Instant::now() + stop_grace;
        let mut exited = false;
        let mut forced = false;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) => {
                    exited = true;
                    break;
                }
                Ok(None) => std::thread::sleep(WAIT_POLL),
                Err(_) => {
                    exited = true;
                    break;
                }
            }
        }
        if !exited {
            forced = true;
            let _ = child.kill();
            let _ = child.wait();
        }
        let graceful = !forced && signaled;
        let parent = self.session_parent(session_id);
        if let Err(e) = self.append_record(
            session_id,
            RecordKind::ClientInstruction,
            json!({
                "turn_stopped": {
                    "request_id": request_id,
                    "session_id": session_id,
                    "graceful": graceful,
                    "forced": forced,
                    "had_active_turn": true,
                }
            }),
            parent,
        ) {
            eprintln!("jita ops: 记录停止结果失败: {e}");
        }
        lock(&self.state).stopping.remove(session_id);
        OperationResult::Ok(OpOutput::TurnStopping {
            session_id: session_id.to_owned(),
            graceful,
            forced,
            had_active_turn: true,
        })
    }

    // --------------------------------------------------------------------- Decide

    fn decide(
        &self,
        request_id: &str,
        session_id: &str,
        intent_key: &str,
        decision: Decision,
    ) -> OperationResult {
        if let Err(e) = validate_session_id(session_id) {
            return OperationResult::Err(e);
        }
        if !self.session_exists(session_id) {
            return not_found(format!("会话 {session_id} 不存在"));
        }
        if intent_key.trim().is_empty() {
            return invalid("intent_key 不能为空");
        }
        let permission_request = match self.find_permission(session_id, intent_key) {
            Ok(r) => r,
            Err(e) => return OperationResult::Err(e),
        };

        // 有回合在跑时子进程正在写同一份日志，执行器不能并发追加。
        // 权限请求本身会让 GDK 结束当前回合，所以正常时序下等到这里时已经空闲。
        let mut state = lock(&self.state);
        if state.stopping.contains(session_id) || running_locked(&mut state, session_id) {
            return invalid("会话回合仍在运行；等当前这一步结束后再批准或拒绝");
        }
        // 先落权限规则，再写会话日志里的完成记录：如果规则保存失败，
        // 日志里就不会出现一条"已决定"的假记录（wait_for 会据此误判）。
        // 规则文件与 `jita agent permission` 是同一份持久化，下一回合生效。
        let path = permission::saved_path();
        let applied = match decision {
            Decision::Approve => {
                let mut gate = PermissionGate::with_saved(vec![], permission::load_saved(&path));
                gate.reply_persist(&permission_request, Reply::Always, &path)
                    .map(|_| ())
            }
            Decision::Reject => {
                let mut rules = permission::load_saved(&path);
                for resource in &permission_request.resources {
                    rules.push(PermissionRule::new(
                        permission_request.action.clone(),
                        resource.clone(),
                        PermissionEffect::Deny,
                    ));
                }
                permission::save_saved(&path, &rules).map(|_| ())
            }
        };
        if let Err(e) = applied {
            return invalid(format!("保存权限决策失败: {e}"));
        }
        let payload = json!({
            "permission_decision": {
                "request_id": request_id,
                "intent_key": intent_key,
                "decision": decision,
                "action": permission_request.action,
                "resources": permission_request.resources,
            }
        });
        let record = match self.append_record(
            session_id,
            RecordKind::ClientInstruction,
            payload,
            self.session_parent(session_id),
        ) {
            Ok(r) => r,
            Err(e) => return invalid(format!("权限规则已保存，但写入会话日志失败: {e}")),
        };
        drop(state);
        OperationResult::Ok(OpOutput::DecisionRecorded {
            session_id: session_id.to_owned(),
            intent_key: intent_key.to_owned(),
            decision,
            seq: record.seq,
        })
    }

    fn find_permission(
        &self,
        session_id: &str,
        intent_key: &str,
    ) -> Result<PermissionRequest, OpError> {
        let path = log_path(&self.dir, session_id);
        let rp = session_log::replay(&path).map_err(|e| OpError::NotFound {
            what: format!("读取会话 {session_id} 日志失败: {e}"),
        })?;
        for record in &rp.records {
            let Some(perm) = record.payload.get("permission") else {
                continue;
            };
            let id = perm["id"].as_str().unwrap_or_default();
            let key = perm["intent_key"].as_str().unwrap_or(id);
            let record_key = record.intent_key.as_deref().unwrap_or_default();
            if id == intent_key || key == intent_key || record_key == intent_key {
                return Ok(PermissionRequest {
                    id: id.to_owned(),
                    action: perm["action"].as_str().unwrap_or("*").to_owned(),
                    resources: string_array(&perm["resources"]),
                    message: perm["message"].as_str().unwrap_or("").to_owned(),
                });
            }
        }
        Err(OpError::NotFound {
            what: format!("找不到待批准请求 {intent_key}"),
        })
    }

    // -------------------------------------------------------------------- WaitFor

    fn wait_for(&self, condition: &WaitCondition, timeout_ms: u64) -> OperationResult {
        let started = Instant::now();
        let timeout = Duration::from_millis(timeout_ms);
        loop {
            if let Some(result) = self.check_wait(condition) {
                return result;
            }
            let elapsed = started.elapsed();
            if elapsed >= timeout {
                return OperationResult::Err(OpError::Timeout {
                    waited_ms: elapsed.as_millis() as u64,
                });
            }
            let remaining = timeout - elapsed;
            std::thread::sleep(WAIT_POLL.min(remaining.max(Duration::from_millis(1))));
        }
    }

    fn check_wait(&self, condition: &WaitCondition) -> Option<OperationResult> {
        match condition {
            WaitCondition::SessionIdle { session_id } => {
                if let Err(e) = validate_session_id(session_id) {
                    return Some(OperationResult::Err(e));
                }
                let Some(summary) = self.session_summary(session_id) else {
                    return Some(not_found(format!("会话 {session_id} 不存在")));
                };
                if !self.is_running(session_id) {
                    return Some(OperationResult::Ok(OpOutput::Event {
                        event: Event::TurnFinished {
                            session_id: session_id.clone(),
                            seq: summary.last_seq.saturating_sub(1),
                        },
                    }));
                }
                None
            }
            WaitCondition::SessionFinished { session_id } => {
                if let Err(e) = validate_session_id(session_id) {
                    return Some(OperationResult::Err(e));
                }
                let Some(summary) = self.session_summary(session_id) else {
                    return Some(not_found(format!("会话 {session_id} 不存在")));
                };
                if !self.is_running(session_id) && self.session_has_finish(session_id) {
                    return Some(OperationResult::Ok(OpOutput::Event {
                        event: Event::TurnFinished {
                            session_id: session_id.clone(),
                            seq: summary.last_seq.saturating_sub(1),
                        },
                    }));
                }
                None
            }
            WaitCondition::NeedsHuman { session_id } => {
                let ids = match session_id {
                    Some(id) => {
                        if let Err(e) = validate_session_id(id) {
                            return Some(OperationResult::Err(e));
                        }
                        if !self.session_exists(id) {
                            return Some(not_found(format!("会话 {id} 不存在")));
                        }
                        vec![id.clone()]
                    }
                    None => self.session_ids(),
                };
                for id in ids {
                    if let Some((seq, what)) = self.pending_human(&id) {
                        return Some(OperationResult::Ok(OpOutput::Event {
                            event: Event::NeedsHuman {
                                session_id: id,
                                seq,
                                what,
                            },
                        }));
                    }
                }
                None
            }
            WaitCondition::AnyEventAfter { session_id, seq } => {
                if let Err(e) = validate_session_id(session_id) {
                    return Some(OperationResult::Err(e));
                }
                if !self.session_exists(session_id) {
                    return Some(not_found(format!("会话 {session_id} 不存在")));
                }
                let path = log_path(&self.dir, session_id);
                let rp = match session_log::replay(&path) {
                    Ok(rp) => rp,
                    Err(e) => {
                        return Some(invalid(format!("读取会话日志失败: {e}")));
                    }
                };
                if let Some(record) = rp.records.iter().find(|r| r.seq > *seq) {
                    return Some(OperationResult::Ok(OpOutput::Event {
                        event: Event::NewRecord {
                            session_id: session_id.clone(),
                            seq: record.seq,
                            record: record.clone(),
                        },
                    }));
                }
                None
            }
        }
    }

    fn session_has_finish(&self, session_id: &str) -> bool {
        let path = log_path(&self.dir, session_id);
        let Ok(rp) = session_log::replay(&path) else {
            return false;
        };
        rp.records.iter().any(|r| {
            matches!(
                r.kind,
                RecordKind::AssistantMessage | RecordKind::ToolResult
            ) || r.payload.get("turn_stopped").is_some()
                || r.payload.get("turn_failed").is_some()
        })
    }

    fn pending_human(&self, session_id: &str) -> Option<(Seq, String)> {
        let path = log_path(&self.dir, session_id);
        let rp = session_log::replay(&path).ok()?;
        self.pending_humans_in(session_id, &rp.records)
            .into_iter()
            .next()
            .map(|pending| (pending.seq, pending.message))
    }

    // ------------------------------------------------------------------ 运行状态

    /// 该会话是否有回合在跑（含正在停止的窗口）。
    pub fn is_running(&self, session_id: &str) -> bool {
        let mut state = lock(&self.state);
        running_locked(&mut state, session_id)
    }

    pub fn is_any_running(&self) -> bool {
        let mut state = lock(&self.state);
        if !state.stopping.is_empty() {
            return true;
        }
        let exited: Vec<String> = state
            .running
            .iter_mut()
            .filter_map(|(id, child)| match child.try_wait() {
                Ok(Some(_)) => Some(id.clone()),
                _ => None,
            })
            .collect();
        for id in exited {
            state.running.remove(&id);
        }
        !state.running.is_empty()
    }

    pub fn running_session(&self) -> Option<String> {
        let mut state = lock(&self.state);
        if let Some(id) = state.stopping.iter().next() {
            return Some(id.clone());
        }
        let exited: Vec<String> = state
            .running
            .iter_mut()
            .filter_map(|(id, child)| match child.try_wait() {
                Ok(Some(_)) => Some(id.clone()),
                _ => None,
            })
            .collect();
        for id in exited {
            state.running.remove(&id);
        }
        state.running.keys().next().cloned()
    }

    // ------------------------------------------------------------ 会话目录与日志

    fn session_ids(&self) -> Vec<String> {
        let mut ids = BTreeSet::new();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());
            if ext != Some("hlog") && ext != Some("workspace") {
                continue;
            }
            if let Some(id) = path.file_stem().and_then(OsStr::to_str) {
                if validate_session_id(id).is_ok() {
                    ids.insert(id.to_owned());
                }
            }
        }
        ids.into_iter().collect()
    }

    fn session_exists(&self, session_id: &str) -> bool {
        log_path(&self.dir, session_id).exists()
            || self.dir.join(format!("{session_id}.workspace")).exists()
    }

    fn session_summary(&self, session_id: &str) -> Option<SessionSummary> {
        let log = log_path(&self.dir, session_id);
        let seed = self.dir.join(format!("{session_id}.workspace"));
        let has_log = log.exists();
        let seed_workspace = std::fs::read_to_string(&seed)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if !has_log && seed_workspace.is_none() {
            return None;
        }
        let (records, last_seq, epoch) = if has_log {
            match session_log::replay(&log) {
                Ok(rp) => (rp.records, rp.next_seq, rp.epoch),
                Err(_) => (Vec::new(), 0, 0),
            }
        } else {
            (Vec::new(), 0, 0)
        };
        let meta = session_meta(&records);
        // 分叉会话是原会话日志的完整拷贝：挂在原会话下面，标题标出分叉点
        let fork = jita_protocol::ops::fork_origin(session_id)
            .filter(|(base, _)| log_path(&self.dir, base).exists());
        // 分叉会话没有自己的标题时沿用原会话 id，不把 `-fork<seq>` 露给人
        let title = meta
            .title
            .unwrap_or_else(|| fork.map_or(session_id, |(base, _)| base).to_owned());
        Some(SessionSummary {
            session_id: session_id.to_owned(),
            title: match fork {
                Some(_) => format!("{title}（分叉）"),
                None => title,
            },
            workspace: meta.workspace.or(seed_workspace).unwrap_or_default(),
            parent: fork.map(|(base, _)| base.to_owned()).or(meta.parent),
            agent: meta.agent,
            driver: has_log.then(|| LOCAL_NODE.to_owned()),
            last_seq,
            epoch,
        })
    }

    fn session_parent(&self, session_id: &str) -> Option<String> {
        let path = log_path(&self.dir, session_id);
        let rp = session_log::replay(&path).ok()?;
        session_meta(&rp.records).parent
    }

    fn session_agent(&self, session_id: &str) -> Option<String> {
        let path = log_path(&self.dir, session_id);
        let rp = session_log::replay(&path).ok()?;
        session_meta(&rp.records).agent
    }

    /// 热备被授予租约后续跑会话（文档 02 自动替补第 4 步）：不写用户消息，
    /// 直接用 driver 传来的参数从副本日志恢复 agent 循环。登记进 `running`，
    /// 之后 StopTurn / 查询都与本机发起的回合一致。
    pub fn resume_session(&self, session_id: &str, spec: &super::multi::RunSpec) -> anyhow::Result<()> {
        let workspace = self.workspace_for(session_id);
        std::fs::create_dir_all(&workspace)?;
        let mut state = lock(&self.state);
        if let Some(child) = state.running.get_mut(session_id) {
            if matches!(child.try_wait(), Ok(None)) {
                anyhow::bail!("会话 {session_id} 已有回合在跑");
            }
        }
        let child = spec.command(session_id, &self.dir, &workspace)?.spawn()?;
        state.running.insert(session_id.to_owned(), child);
        Ok(())
    }

    /// 会话在本执行器里是否还有回合在跑（子进程未退出）。
    pub fn turn_running(&self, session_id: &str) -> bool {
        let mut state = lock(&self.state);
        match state.running.get_mut(session_id) {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn workspace_for(&self, session_id: &str) -> PathBuf {
        let seed = self.dir.join(format!("{session_id}.workspace"));
        if let Ok(text) = std::fs::read_to_string(&seed) {
            let text = text.trim();
            if !text.is_empty() {
                return PathBuf::from(text);
            }
        }
        // 旧会话（dev 命令生成）没有种子文件；按旧 GUI 的 slug 约定回退，
        // 保证单机旧数据仍在原工作区续跑。
        let base = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("jita")
            .join("ws")
            .join(legacy_workspace_slug(session_id))
    }

    fn unique_session_id(&self, title: &str) -> String {
        let base: String = title
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(MAX_SLUG_ASCII)
            .collect::<String>()
            .to_ascii_lowercase();
        let base = if base.is_empty() {
            "s".to_owned()
        } else {
            base
        };
        if !self.session_exists(&base) {
            return base;
        }
        let mut n = 2u64;
        loop {
            let candidate = format!("{base}-{n}");
            if !self.session_exists(&candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    fn append_record(
        &self,
        session_id: &str,
        kind: RecordKind,
        payload: Value,
        parent: Option<String>,
    ) -> Result<Record> {
        let path = log_path(&self.dir, session_id);
        let (mut log, _) = SessionLog::open(&path, session_id, 0)?;
        log.append(kind, payload, |record| {
            if let Some(parent) = &parent {
                record.parent = Some(parent.clone());
            }
        })
    }

    // ---------------------------------------------------------- requestId 持久化

    fn persist(&self, request: &OperationRequest, result: &OperationResult) -> Result<()> {
        let line = json!({
            "request_id": request.request_id,
            "request": request,
            "result": result,
        });
        let mut bytes = serde_json::to_vec(&line)?;
        bytes.push(b'\n');
        let mut guard = lock(&self.log_file);
        if guard.is_none() {
            *guard = open_ops_log(&self.ops_log).ok();
        }
        let Some(file) = guard.as_mut() else {
            anyhow::bail!("无法打开 {}", self.ops_log.display());
        };
        file.write_all(&bytes)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    }
}

/// 执行线程异常退出时唤醒等待者，避免同 request_id 的调用永久阻塞。
struct FinishGuard {
    slot: Arc<RequestSlot>,
    result: Option<OperationResult>,
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        if self.result.is_none() {
            self.slot.complete(OperationResult::Err(OpError::Invalid {
                reason: "操作执行器内部异常；可以换一个 request_id 重试".into(),
            }));
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn running_locked(state: &mut ExecState, session_id: &str) -> bool {
    if state.stopping.contains(session_id) {
        return true;
    }
    let exited = match state.running.get_mut(session_id) {
        Some(child) => match child.try_wait() {
            Ok(Some(_)) => true,
            _ => false,
        },
        None => return false,
    };
    if exited {
        state.running.remove(session_id);
        false
    } else {
        true
    }
}

fn remove_exited(state: &mut ExecState) {
    let exited: Vec<String> = state
        .running
        .iter_mut()
        .filter_map(|(id, child)| match child.try_wait() {
            Ok(Some(_)) => Some(id.clone()),
            _ => None,
        })
        .collect();
    for id in exited {
        state.running.remove(&id);
    }
}

fn pending_message(value: &Value, action: &str, resources: &[String]) -> String {
    value["message"]
        .as_str()
        .filter(|m| !m.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{action} {}", resources.join(",")))
}

fn open_ops_log(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(path)?)
}

fn load_requests(path: &Path) -> HashMap<String, Arc<RequestSlot>> {
    let mut out = HashMap::new();
    // 只接受普通文件。若路径被目录或特殊文件占用，逐行读取会反复报错，
    // 既读不出记录，也不能在同一个错误上空转。
    let Ok(meta) = std::fs::metadata(path) else {
        return out;
    };
    if !meta.is_file() {
        return out;
    }
    let Ok(file) = File::open(path) else {
        return out;
    };
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            // 读错误通常是文件级问题（编码、I/O），继续读只会重复失败。
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            // 崩溃可能留下半行；跳过坏行，不拖垮整个执行器。
            continue;
        };
        let Some(request_id) = value["request_id"].as_str() else {
            continue;
        };
        let Ok(result) = serde_json::from_value::<OperationResult>(value["result"].clone()) else {
            continue;
        };
        let slot = Arc::new(RequestSlot::running());
        slot.complete(result);
        // 以首次结果为准；理论上同一 request_id 只写一行。
        out.entry(request_id.to_owned()).or_insert(slot);
    }
    out
}

fn validate_session_id(session_id: &str) -> Result<(), OpError> {
    let path = Path::new(session_id);
    let safe = !session_id.is_empty()
        && session_id != "."
        && session_id != ".."
        && !session_id.contains('/')
        && !session_id.contains('\\')
        && !session_id.contains('\0')
        && matches!(
            path.components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(name)] if *name == OsStr::new(session_id)
        );
    if safe {
        Ok(())
    } else {
        Err(OpError::Invalid {
            reason: format!("非法的会话 id：{session_id:?}"),
        })
    }
}

fn invalid(reason: impl Into<String>) -> OperationResult {
    OperationResult::Err(OpError::Invalid {
        reason: reason.into(),
    })
}

fn not_found(what: impl Into<String>) -> OperationResult {
    OperationResult::Err(OpError::NotFound { what: what.into() })
}

/// 与 goose `Message::user().with_text(...)` 的 JSON 形状保持一致，
/// 让 GDK 重放和 GUI 时间线都能直接读取。
fn user_message_payload(text: &str) -> Value {
    json!({
        "id": null,
        "role": "user",
        "created": session_log::now_ms() / 1_000,
        "content": [{"type": "text", "text": text}],
        "metadata": {"userVisible": true, "agentVisible": true},
    })
}

/// GUI 旧版用 `slug(title, 0)` 生成工作区名；没有种子文件的旧会话
/// 续跑时必须继续落到同一个目录，否则会把工作区悄悄换掉。
fn legacy_workspace_slug(session_id: &str) -> String {
    let ascii: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(MAX_SLUG_ASCII)
        .collect();
    if ascii.is_empty() {
        "s1".to_owned()
    } else {
        format!("{}-1", ascii.to_ascii_lowercase())
    }
}

fn string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Default)]
struct SessionMeta {
    title: Option<String>,
    workspace: Option<String>,
    parent: Option<String>,
    agent: Option<String>,
}

fn session_meta(records: &[Record]) -> SessionMeta {
    let mut meta = SessionMeta::default();
    for record in records {
        if let Some(created) = record.payload.get("session_created") {
            if meta.title.is_none() {
                meta.title = created["title"].as_str().map(str::to_owned);
            }
            if meta.workspace.is_none() {
                meta.workspace = created["workspace"].as_str().map(str::to_owned);
            }
            if meta.parent.is_none() {
                meta.parent = created["parent"].as_str().map(str::to_owned);
            }
            if meta.agent.is_none() {
                meta.agent = created["agent"].as_str().map(str::to_owned);
            }
        }
        if meta.parent.is_none() {
            meta.parent = record.parent.clone();
        }
    }
    meta
}

fn permission_resolved(
    records: &[Record],
    index: usize,
    id: &str,
    action: &str,
    resources: &[String],
) -> bool {
    for later in &records[index + 1..] {
        if let Some(decision) = later.payload.get("permission_decision") {
            let key = decision["intent_key"].as_str().unwrap_or_default();
            if !id.is_empty() && key == id {
                return true;
            }
            if decision["action"].as_str() == Some(action)
                && string_array(&decision["resources"]) == resources
            {
                return true;
            }
        }
        if let Some(replied) = later.payload.get("permission_replied") {
            if replied["id"].as_str() == Some(id) {
                return true;
            }
        }
        if let Some(denied) = later.payload.get("permission_denied") {
            if denied["action"].as_str() == Some(action)
                && denied["resource"]
                    .as_str()
                    .is_some_and(|r| resources.iter().any(|x| x == r))
            {
                return true;
            }
        }
    }
    // 持久化的「总是允许 / 总是拒绝」也算已决定，下一回合即可生效。
    let saved = permission::load_saved(&permission::saved_path());
    let gate = PermissionGate::with_saved(vec![], saved);
    if resources.is_empty() {
        return gate.effect(action, "*") != PermissionEffect::Ask;
    }
    gate.effects_for(action, resources)
        .iter()
        .all(|effect| *effect != PermissionEffect::Ask)
}

fn send_sigint(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-INT", &pid.to_string()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_escape_session_ids() {
        for id in ["", ".", "..", "a/b", "../x", "/abs", "a\\b", "a\0b"] {
            assert!(validate_session_id(id).is_err(), "{id:?} 应被拒绝");
        }
        for id in ["s1", "会话-1", "abc_123"] {
            assert!(validate_session_id(id).is_ok(), "{id:?} 应被接受");
        }
    }

    #[test]
    fn legacy_workspace_slug_matches_old_gui_convention() {
        assert_eq!(legacy_workspace_slug("s1"), "s1-1");
        assert_eq!(legacy_workspace_slug(""), "s1");
        assert_eq!(legacy_workspace_slug("Session_42"), "session42-1");
    }

    #[test]
    fn accumulated_send_results_are_persisted_and_reloaded() {
        let dir = std::env::temp_dir().join(format!(
            "jita-ops-{}-{}",
            std::process::id(),
            session_log::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let ex = OpExecutor::new(&dir);
        let req = OperationRequest {
            request_id: "r1".into(),
            actor: Actor::Human,
            op: Operation::ListSessions,
        };
        let first = ex.execute(req.clone());
        assert!(matches!(
            first,
            OperationResult::Ok(OpOutput::Sessions { .. })
        ));

        // 新执行器从 ops.jsonl 载入首次结果，不重新执行。
        let ex2 = OpExecutor::new(&dir);
        let again = ex2.execute(req);
        assert_eq!(first, again);

        // agent 的 decide 被拒绝，且拒绝结果同样按 request_id 持久化。
        let denied = OperationRequest {
            request_id: "r-deny".into(),
            actor: Actor::Agent {
                session_id: "s1".into(),
            },
            op: Operation::Decide {
                session_id: "s1".into(),
                intent_key: "p1".into(),
                decision: Decision::Approve,
            },
        };
        let first_denied = ex.execute(denied.clone());
        assert!(matches!(
            first_denied,
            OperationResult::Err(OpError::Denied { .. })
        ));
        assert_eq!(first_denied, OpExecutor::new(&dir).execute(denied));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_request_id_is_rejected_before_side_effects() {
        let dir = std::env::temp_dir().join(format!(
            "jita-ops-empty-{}-{}",
            std::process::id(),
            session_log::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let ex = OpExecutor::new(&dir);
        let result = ex.execute(OperationRequest {
            request_id: "  ".into(),
            actor: Actor::Human,
            op: Operation::ListSessions,
        });
        assert!(matches!(
            result,
            OperationResult::Err(OpError::Invalid { ref reason }) if reason.contains("request_id")
        ));
        let log = std::fs::read_to_string(dir.join("ops.jsonl")).unwrap_or_default();
        assert!(
            log.lines().all(|line| line.trim().is_empty()),
            "空 request_id 不应留下幂等记录"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_failure_is_reported_instead_of_silently_returning_ok() {
        let dir = std::env::temp_dir().join(format!(
            "jita-ops-persist-{}-{}",
            std::process::id(),
            session_log::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ops.jsonl")).unwrap();
        let ex = OpExecutor::new(&dir);
        let request = OperationRequest {
            request_id: "r-persist-fail".into(),
            actor: Actor::Human,
            op: Operation::ListSessions,
        };
        let result = ex.execute(request.clone());
        assert!(matches!(
            result,
            OperationResult::Err(OpError::Invalid { ref reason })
                if reason.contains("幂等记录") && reason.contains("不要复用")
        ));
        assert_eq!(ex.execute(request), result, "同一进程内也返回不确定结果");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn stop_turn_reports_whether_stop_was_graceful() {
        let dir = std::env::temp_dir().join(format!(
            "jita-ops-stop-{}-{}",
            std::process::id(),
            session_log::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let ex = OpExecutor::new(&dir);
        std::fs::write(dir.join("s1.workspace"), dir.display().to_string()).unwrap();
        let child = Command::new("sleep").arg("30").spawn().unwrap();
        lock(&ex.state).running.insert("s1".into(), child);

        let result = ex.execute(OperationRequest {
            request_id: "r-stop".into(),
            actor: Actor::Human,
            op: Operation::StopTurn {
                session_id: "s1".into(),
            },
        });
        match result {
            OperationResult::Ok(OpOutput::TurnStopping {
                graceful,
                forced,
                had_active_turn,
                ..
            }) => {
                assert!(had_active_turn, "应报告确有活动回合");
                assert!(graceful, "sleep 收到 SIGINT 后应在截止时间内退出");
                assert!(!forced, "未到截止时间不应 SIGKILL");
            }
            other => panic!("StopTurn 返回意外结果: {other:?}"),
        }
        assert!(!ex.is_running("s1"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
