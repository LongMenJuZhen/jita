//! 节点通路：UI 不持有 agent 状态，只扫描会话目录、重放日志、起停子进程。
//! 日志是唯一真相（文档 13 原则 1）。

use anyhow::{Result, anyhow};
use jita_core::log_path;
use jita_core::session_log;
use jita_protocol::RecordKind;
use jita_protocol::ops::{
    Actor, OpError, OpOutput, Operation, OperationRequest, OperationResult,
    SessionSummary as OpSessionSummary,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::link::SessionSummary;
use crate::node::ops::{OpExecutor, SendOptions};
use crate::node::scan::scan_sessions;

static GUI_REQUEST_SEQ: AtomicU64 = AtomicU64::new(0);

/// 时间线里的一行：直接由日志记录投影而来。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineRow {
    User(String),
    Agent(String),
    Tool {
        seq: u64,
        name: String,
        args: String,
        result: String,
        external: bool,
    },
    Checkpoint {
        seq: u64,
        workspace: String,
    },
    Epoch {
        seq: u64,
        epoch: u64,
    },
    Instruction(String),
    Notice(String),
    /// 文档 15 阶段 F：权限询问 / 拒绝（从 ClientInstruction 解析）
    Permission {
        status: String,
        action: String,
        resource: String,
    },
    /// todo 看板（从 todo / todowrite 工具调用解析）
    Todo(Vec<(String, String)>),
    /// hooks 反馈（JITA_AGENT_HOOKS=1 时落盘的 ClientInstruction）
    Hook(String),
}

pub struct NodeHandle {
    pub dir: PathBuf,
    executor: Arc<OpExecutor>,
    /// GUI 自己启动的会话；停止只作用于它，不误伤 MCP / daemon 的回合。
    active_session: Option<String>,
    /// 上一次 Tick 是否看到回合在跑；用于把「运行 → 空闲」转成一次结束通知。
    was_running: bool,
}

impl NodeHandle {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            executor: Arc::new(OpExecutor::new(&dir)),
            dir,
            active_session: None,
            was_running: false,
        }
    }

    /// GUI 只构造操作请求；执行语义统一在 [`OpExecutor`]。
    pub fn execute(&self, request: OperationRequest) -> OperationResult {
        self.executor.execute(request)
    }

    pub fn sessions(&self) -> Vec<SessionSummary> {
        scan_sessions(&self.dir).unwrap_or_default()
    }

    pub fn timeline(&self, session: &str) -> Vec<TimelineRow> {
        let replay = match session_log::replay(&log_path(&self.dir, session)) {
            Ok(rp) => rp,
            Err(_) => return Vec::new(),
        };
        let mut rows = Vec::new();
        for r in &replay.records {
            match r.kind {
                RecordKind::UserMessage => {
                    let t = first_text(&r.payload);
                    // goose 把工具结果也记为 UserMessage(toolResponse)，文本为空；
                    // 结果已在工具行里显示，不再渲染一个空气泡。
                    if !t.is_empty() {
                        rows.push(TimelineRow::User(t));
                    }
                }
                RecordKind::AssistantMessage => {
                    let t = first_text(&r.payload);
                    if !t.is_empty() {
                        rows.push(TimelineRow::Agent(t));
                    }
                }
                RecordKind::ToolIntent => {
                    let v = &r.payload;
                    let name = v["tool"].as_str().unwrap_or("tool").to_owned();
                    // 时间线只显示一眼能读的参数，完整记录在日志里（点开才看）
                    let args = v["args"]["path"]
                        .as_str()
                        .or_else(|| v["args"]["content"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| compact(&v["args"].to_string()));
                    let external = v["external"].as_bool().unwrap_or(false);
                    rows.push(TimelineRow::Tool {
                        seq: r.seq,
                        name,
                        args,
                        result: "…".into(),
                        external,
                    });
                    // 文档 15 阶段 F：todo 看板（从工具调用参数解析当前清单）
                    if matches!(v["tool"].as_str().unwrap_or(""), "todo" | "todowrite") {
                        if let Some(arr) = v["args"]["todos"].as_array() {
                            let items: Vec<(String, String)> = arr
                                .iter()
                                .map(|t| {
                                    (
                                        t["status"].as_str().unwrap_or("pending").to_owned(),
                                        t["content"].as_str().unwrap_or("").to_owned(),
                                    )
                                })
                                .collect();
                            rows.push(TimelineRow::Todo(items));
                        }
                    }
                }
                RecordKind::ToolResult => {
                    let v = &r.payload;
                    let summary = if let Some(bytes) = v["result"]["bytes"].as_u64() {
                        format!("{bytes} bytes")
                    } else if let Some(path) = v["result"]["path"].as_str() {
                        format!("ok · {path}")
                    } else {
                        "完成".into()
                    };
                    if let Some(TimelineRow::Tool { result, .. }) = rows
                        .iter_mut()
                        .rev()
                        .find(|row| matches!(row, TimelineRow::Tool { .. }))
                    {
                        *result = summary;
                    }
                }
                RecordKind::Checkpoint => {
                    rows.push(TimelineRow::Checkpoint {
                        seq: r.seq,
                        workspace: r.workspace.clone().unwrap_or_default(),
                    });
                }
                RecordKind::EpochBarrier => rows.push(TimelineRow::Epoch {
                    seq: r.seq,
                    epoch: r.epoch,
                }),
                RecordKind::ClientInstruction => {
                    // 文档 15 阶段 F：权限卡片 / hooks 反馈优先；其余是普通指令。
                    let v = &r.payload;
                    if let Some(perm) = v.get("permission") {
                        let resource = perm["resources"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str())
                                    .collect::<Vec<_>>()
                                    .join(",")
                            })
                            .unwrap_or_else(|| "*".into());
                        rows.push(TimelineRow::Permission {
                            status: "待批准".into(),
                            action: perm["action"].as_str().unwrap_or("*").to_owned(),
                            resource,
                        });
                        if let Some(fb) = v.get("hook_feedback").and_then(|x| x.as_array()) {
                            rows.push(TimelineRow::Hook(join_feedback(fb)));
                        }
                    } else if let Some(den) = v.get("permission_denied") {
                        rows.push(TimelineRow::Permission {
                            status: "已拒绝".into(),
                            action: den["action"].as_str().unwrap_or("*").to_owned(),
                            resource: den["resource"].as_str().unwrap_or("*").to_owned(),
                        });
                    } else if let Some(hook) = v.get("hook") {
                        let fb = hook["feedback"]
                            .as_array()
                            .map(|a| join_feedback(a.as_slice()))
                            .unwrap_or_default();
                        rows.push(TimelineRow::Hook(fb));
                    } else {
                        rows.push(TimelineRow::Instruction(compact(&r.payload.to_string())));
                    }
                }
            }
        }
        rows
    }

    /// 通过唯一执行器新建会话；会话目录、`.workspace` 种子和父会话元数据
    /// 都由执行器按统一约定写入。
    pub fn create_session(
        &self,
        title: &str,
        workspace: &std::path::Path,
        agent: Option<&str>,
    ) -> Result<OpSessionSummary> {
        let request = OperationRequest {
            request_id: next_request_id("gui-create"),
            actor: Actor::Human,
            op: Operation::CreateSession {
                title: title.to_owned(),
                workspace: workspace.display().to_string(),
                parent: None,
                agent: agent.map(str::to_owned),
            },
        };
        match self.execute(request) {
            OperationResult::Ok(OpOutput::SessionCreated { session }) => Ok(session),
            OperationResult::Ok(other) => Err(anyhow!("新建会话返回了意外结果: {other:?}")),
            OperationResult::Err(e) => Err(anyhow!(describe_op_error(&e))),
        }
    }

    /// 通过执行器启动（或续跑）一个回合；子进程由执行器持有，不阻塞 UI。
    pub fn start(
        &mut self,
        session: &str,
        steps: usize,
        provider: bool,
        task: &str,
        agent_id: &str,
        // 文档 15 阶段 Q：命令级 `model` 覆盖（opencode switchModel）。
        model_override: Option<&str>,
    ) -> Result<()> {
        let options = SendOptions {
            steps,
            step_delay_ms: 180,
            provider,
            agent: Some(agent_id.to_owned()),
            model_override: model_override.map(str::to_owned),
            ..SendOptions::default()
        };
        let request = OperationRequest {
            request_id: next_request_id("gui-send"),
            actor: Actor::Human,
            op: Operation::SendMessage {
                session_id: session.to_owned(),
                text: task.to_owned(),
            },
        };
        match self.executor.execute_with_options(request, &options) {
            OperationResult::Ok(OpOutput::MessageAccepted { .. }) => {
                self.active_session = Some(session.to_owned());
                self.was_running = true;
                Ok(())
            }
            OperationResult::Ok(other) => Err(anyhow!("发送消息返回了意外结果: {other:?}")),
            OperationResult::Err(e) => Err(anyhow!(describe_op_error(&e))),
        }
    }

    /// Ctrl+. 停止：后台请求执行器语义化停止（SIGINT → 15 秒 → SIGKILL），
    /// 不阻塞界面。日志已提交的步骤不会重复。
    pub fn stop(&self) {
        let Some(session_id) = self.active_session.clone() else {
            return;
        };
        let executor = self.executor.clone();
        let request_id = next_request_id("gui-stop");
        let spawn = std::thread::Builder::new()
            .name("jita-gui-stop".into())
            .spawn(move || {
                let request = OperationRequest {
                    request_id,
                    actor: Actor::Human,
                    op: Operation::StopTurn { session_id },
                };
                if let OperationResult::Err(e) = executor.execute(request) {
                    eprintln!("jita gui: 停止回合失败: {}", describe_op_error(&e));
                }
            });
        if let Err(e) = spawn {
            eprintln!("jita gui: 启动停止线程失败: {e}");
        }
    }

    pub fn running(&self) -> bool {
        self.active_session
            .as_deref()
            .is_some_and(|id| self.executor.is_running(id))
    }

    pub fn running_session(&self) -> Option<String> {
        self.active_session.clone()
    }

    /// 子进程是否已退出（Tick 时调用）。
    pub fn poll_exited(&mut self) -> bool {
        let running = self.running();
        let done = self.was_running && !running;
        self.was_running = running;
        if done {
            self.active_session = None;
        }
        done
    }
}

fn next_request_id(prefix: &str) -> String {
    let seq = GUI_REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "{prefix}-{}-{}-{seq}",
        std::process::id(),
        jita_core::session_log::now_ms()
    )
}

fn describe_op_error(error: &OpError) -> String {
    match error {
        OpError::Timeout { waited_ms } => format!("操作超时（等待 {waited_ms} ms）"),
        OpError::Denied { reason } => format!("操作被拒绝：{reason}"),
        OpError::NeedsHuman { what } => format!("需要人批准：{what}"),
        OpError::Unreachable { what } => format!("不可达：{what}"),
        OpError::NotFound { what } => format!("未找到：{what}"),
        OpError::Invalid { reason } => format!("无效操作：{reason}"),
        OpError::Duplicate { request_id } => format!("重复请求：{request_id}"),
    }
}

fn first_text(payload: &serde_json::Value) -> String {
    // goose 的 Message 内容在 content 数组里；脚本模式下是简单文本
    if let Some(s) = payload.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = payload["content"].as_array() {
        for c in arr {
            if let Some(t) = c["text"].as_str().or_else(|| c["Text"]["text"].as_str()) {
                if !t.is_empty() {
                    return t.to_owned();
                }
            }
        }
    }
    String::new()
}

fn compact(s: &str) -> String {
    let flat = s.replace('\n', " ");
    if flat.chars().count() > 96 {
        let mut out: String = flat.chars().take(96).collect();
        out.push('…');
        out
    } else {
        flat
    }
}

/// 文档 15 阶段 F：把 hooks 反馈数组拼成一行可读文本。
fn join_feedback(arr: &[serde_json::Value]) -> String {
    arr.iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join(" · ")
}
