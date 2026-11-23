//! 节点通路：界面只向唯一执行器发操作请求，再重放会话日志做投影。
//! 日志是唯一真相（docs/02）；`active_session` 这类界面自管状态不再保留。

use anyhow::{Result, anyhow};
use jita_core::log_path;
use jita_core::session_log;
use jita_protocol::ops::{
    Actor, Decision, OpError, OpOutput, Operation, OperationRequest, OperationResult,
    SessionSummary, WaitCondition,
};
use jita_protocol::{RecordKind, SideEffectClass, TaskMetrics};
use serde_json::Value;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::node::ops::{OpExecutor, PendingHuman, SendOptions, WaitOutcome};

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
        /// 与 ToolIntent 的幂等键配对；旧记录没有该字段时回退按时间顺序配对。
        intent_key: Option<String>,
        /// `timeout` / `cancelled` 等结构化工具错误，用于一行提示的配色。
        error_kind: Option<String>,
    },
    Checkpoint {
        seq: u64,
        workspace: String,
    },
    Epoch {
        seq: u64,
        epoch: u64,
        /// 这个 epoch 由哪个节点驱动（多机接力写进 EpochBarrier；旧日志没有）
        driver: Option<String>,
        /// 自动替补：原 driver 失联后由 `driver` 接管
        takeover_from: Option<String>,
        /// 空闲会话被另一台机器开始新回合时接手
        claimed_from: Option<String>,
        /// 追平时把本地未推送的旧提交另存成的分叉会话
        forked: Option<String>,
        /// 该分叉已经在本机被丢弃（`discarded/` 里有它）
        fork_discarded: bool,
    },
    Instruction(String),
    Notice(String),
    /// 文档 15 阶段 F：权限询问 / 拒绝（从 ClientInstruction 解析）
    Permission {
        seq: u64,
        session_id: String,
        status: String,
        action: String,
        resource: String,
        message: String,
        /// 只有仍待批准、且来自权限询问的卡片才能交给 `Decide`。
        intent_key: Option<String>,
    },
    /// 无人值守时被暂停、只提示人查看的操作；没有可伪造的批准记录。
    NeedsHuman {
        seq: u64,
        action: String,
        resource: String,
        message: String,
    },
    /// 回合结束事件：优雅停止、强制停止，或停止时本来就没有运行回合。
    Stopped(String),
    /// todo 看板（从 todo / todowrite 工具调用解析）
    Todo(Vec<(String, String)>),
    /// hooks 反馈（JITA_AGENT_HOOKS=1 时落盘的 ClientInstruction）
    Hook(String),
}

/// 单个会话的完整只读投影。顶栏、时间线与指标都从这里取，不在界面另算状态。
#[derive(Clone, Debug, Default)]
pub struct SessionProjection {
    pub rows: Vec<TimelineRow>,
    pub metrics: TaskMetrics,
    pub degraded: Option<String>,
    pub external_paused: Option<String>,
    /// 当前 epoch 的 driver 节点（最后一个带 driver 的 EpochBarrier）
    pub driver: Option<String>,
    /// 本回合有外部操作在「没有热备在线」时执行（文档 02「当前没有副本」）
    pub replica_absent: bool,
}

/// 停止结果由执行器返回：优雅退出、15 秒后强制结束，或本来就没有回合。
#[derive(Clone, Debug)]
pub struct StopReport {
    pub session_id: String,
    pub graceful: bool,
    pub forced: bool,
    pub had_active_turn: bool,
}

#[derive(Clone)]
pub struct NodeHandle {
    pub dir: PathBuf,
    executor: Arc<OpExecutor>,
}

impl Hash for NodeHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.dir.hash(state);
        // 同一进程里共用同一个执行器；用地址区分不同执行器实例。
        Arc::as_ptr(&self.executor).hash(state);
    }
}

impl NodeHandle {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            executor: Arc::new(OpExecutor::new(&dir)),
            dir,
        }
    }

    /// GUI 只构造操作请求；执行语义统一在 [`OpExecutor`]。
    pub fn execute(&self, request: OperationRequest) -> OperationResult {
        self.executor.execute(request)
    }

    pub fn sessions(&self) -> Vec<SessionSummary> {
        self.executor.session_summaries()
    }

    pub fn pending_humans(&self) -> Vec<PendingHuman> {
        self.executor.pending_humans()
    }

    pub fn running_sessions(&self) -> Vec<String> {
        self.executor.running_sessions()
    }

    pub fn stopping_sessions(&self) -> Vec<String> {
        self.executor.stopping_sessions()
    }

    pub fn running(&self, session_id: &str) -> bool {
        self.executor.is_running(session_id)
    }

    /// 用执行器的 `WaitFor { AnyEventAfter }` 等当前会话的新记录；
    /// 放在 GUI 后台任务里，不会占用 request_id。
    pub fn wait_for_new_event(
        &self,
        session: &str,
        after_seq: u64,
        timeout: Duration,
    ) -> WaitOutcome {
        self.executor.wait_for_event(
            &WaitCondition::AnyEventAfter {
                session_id: session.to_owned(),
                seq: after_seq,
            },
            timeout,
        )
    }

    /// 兼容旧调用点：只返回时间线。
    pub fn timeline(&self, session: &str) -> Vec<TimelineRow> {
        self.projection(session).rows
    }

    pub fn projection(&self, session: &str) -> SessionProjection {
        let replay = match session_log::replay(&log_path(&self.dir, session)) {
            Ok(rp) => rp,
            Err(_) => return SessionProjection::default(),
        };
        let pending = self.executor.pending_humans_for(session);
        let pending_seqs: HashSet<u64> = pending.iter().map(|p| p.seq).collect();
        let mut rows = Vec::new();
        let mut stopped_row: Option<usize> = None;

        for record in &replay.records {
            match record.kind {
                RecordKind::UserMessage => {
                    let text = first_text(&record.payload);
                    // goose 把工具结果也记为 UserMessage(toolResponse)，文本为空；
                    // 结果已在工具行里显示，不再渲染一个空气泡。
                    if !text.is_empty() {
                        rows.push(TimelineRow::User(text));
                        stopped_row = None;
                    }
                }
                RecordKind::AssistantMessage => {
                    let text = first_text(&record.payload);
                    if !text.is_empty() {
                        rows.push(TimelineRow::Agent(text));
                    }
                }
                RecordKind::ToolIntent => {
                    let payload = &record.payload;
                    let name = payload["tool"].as_str().unwrap_or("tool").to_owned();
                    // 时间线只显示一眼能读的参数，完整记录在日志里（点开才看）。
                    let args = payload["args"]["path"]
                        .as_str()
                        .or_else(|| payload["args"]["filePath"].as_str())
                        .or_else(|| payload["args"]["command"].as_str())
                        .or_else(|| payload["args"]["content"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| compact(&payload["args"].to_string()));
                    let external = record
                        .side_effect
                        .is_some_and(|class| class != SideEffectClass::Internal)
                        || payload["external"].as_bool().unwrap_or(false)
                        || matches!(name.as_str(), "external_push" | "send_message");
                    rows.push(TimelineRow::Tool {
                        seq: record.seq,
                        name: name.clone(),
                        args,
                        result: "…".into(),
                        external,
                        intent_key: record.intent_key.clone(),
                        error_kind: None,
                    });
                    // 文档 15 阶段 F：todo 看板（从工具调用参数解析当前清单）
                    if matches!(name.as_str(), "todo" | "todowrite") {
                        if let Some(arr) = payload["args"]["todos"].as_array() {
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
                    let result = &record.payload["result"];
                    let fallback_name = result["error"]["tool"].as_str().unwrap_or("tool");
                    let (summary, error_kind) = tool_result_summary(result, fallback_name);
                    // 优先按 intent_key 配对；旧日志没有键时退回最近一条工具行。
                    let position = record
                        .intent_key
                        .as_deref()
                        .and_then(|key| {
                            rows.iter().rposition(|row| {
                                matches!(
                                    row,
                                    TimelineRow::Tool { intent_key: Some(k), .. } if k == key
                                )
                            })
                        })
                        .or_else(|| {
                            rows.iter()
                                .rposition(|row| matches!(row, TimelineRow::Tool { .. }))
                        });
                    if let Some(index) = position {
                        if let TimelineRow::Tool {
                            result: slot,
                            error_kind: kind,
                            ..
                        } = &mut rows[index]
                        {
                            *slot = summary;
                            *kind = error_kind;
                        }
                    }
                }
                RecordKind::Checkpoint => {
                    rows.push(TimelineRow::Checkpoint {
                        seq: record.seq,
                        workspace: record.workspace.clone().unwrap_or_default(),
                    });
                }
                RecordKind::EpochBarrier => {
                    let field = |k: &str| record.payload[k].as_str().map(str::to_owned);
                    let fork_discarded = field("forked").is_some_and(|f| {
                        std::fs::read_dir(self.dir.join("discarded")).is_ok_and(|entries| {
                            entries.flatten().any(|e| {
                                e.file_name().to_string_lossy().starts_with(&format!("{f}-"))
                            })
                        })
                    });
                    rows.push(TimelineRow::Epoch {
                        fork_discarded,
                        seq: record.seq,
                        epoch: record.epoch,
                        driver: field("driver"),
                        takeover_from: field("takeover_from"),
                        claimed_from: field("claimed_from"),
                        forked: field("forked"),
                    })
                }
                RecordKind::ClientInstruction => {
                    // 文档 15 阶段 F：权限卡片 / hooks 反馈优先；其余是普通指令。
                    let payload = &record.payload;
                    if let Some(perm) = payload.get("permission") {
                        let action = perm["action"].as_str().unwrap_or("*").to_owned();
                        let resource = resource_text(&perm["resources"]);
                        let id = perm["id"].as_str().unwrap_or_default();
                        let intent_key = perm["intent_key"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .or(record.intent_key.as_deref())
                            .or((!id.is_empty()).then_some(id))
                            .map(str::to_owned);
                        rows.push(TimelineRow::Permission {
                            seq: record.seq,
                            session_id: record.session_id.clone(),
                            status: if pending_seqs.contains(&record.seq) {
                                "待批准".into()
                            } else {
                                "已决定".into()
                            },
                            action,
                            resource,
                            message: perm["message"].as_str().unwrap_or_default().to_owned(),
                            intent_key,
                        });
                        if let Some(fb) = payload.get("hook_feedback").and_then(|x| x.as_array()) {
                            rows.push(TimelineRow::Hook(join_feedback(fb)));
                        }
                    } else if let Some(decision) = payload.get("permission_decision") {
                        apply_permission_decision(&mut rows, decision);
                    } else if let Some(denied) = payload.get("permission_denied") {
                        rows.push(TimelineRow::Permission {
                            seq: record.seq,
                            session_id: record.session_id.clone(),
                            status: "已拒绝".into(),
                            action: denied["action"].as_str().unwrap_or("*").to_owned(),
                            resource: denied["resource"].as_str().unwrap_or("*").to_owned(),
                            message: denied["reason"].as_str().unwrap_or_default().to_owned(),
                            intent_key: None,
                        });
                    } else if let Some(needs) = payload.get("needs_human") {
                        let action = needs["action"].as_str().unwrap_or("*").to_owned();
                        let resource = resource_text(&needs["resources"]);
                        rows.push(TimelineRow::NeedsHuman {
                            seq: record.seq,
                            action: action.clone(),
                            resource: resource.clone(),
                            message: needs["message"]
                                .as_str()
                                .filter(|m| !m.trim().is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("{action} {resource}")),
                        });
                    } else if let Some(stopped) = payload.get("turn_stopped") {
                        let had_active = stopped["had_active_turn"].as_bool();
                        let forced = stopped["forced"].as_bool().unwrap_or(false);
                        let label = if had_active == Some(false) {
                            "当前没有运行回合".to_owned()
                        } else if forced {
                            "已强制停止".to_owned()
                        } else {
                            "已停止".to_owned()
                        };
                        // agent-run 先写 reason=cancelled，执行器随后补 graceful/forced；
                        // 同一回合只保留一行，强制停止优先覆盖。
                        if let Some(index) = stopped_row {
                            rows[index] = TimelineRow::Stopped(label);
                        } else {
                            rows.push(TimelineRow::Stopped(label));
                            stopped_row = Some(rows.len() - 1);
                        }
                    } else if let Some(failed) = payload.get("turn_failed") {
                        rows.push(TimelineRow::Notice(format!(
                            "回合启动失败：{}",
                            failed["reason"].as_str().unwrap_or("未知原因")
                        )));
                    } else if let Some(hook) = payload.get("hook") {
                        let feedback = hook["feedback"]
                            .as_array()
                            .map(|a| join_feedback(a.as_slice()))
                            .unwrap_or_default();
                        rows.push(TimelineRow::Hook(feedback));
                    } else if payload.get("provider_fallback").is_some()
                        || payload.get("external_paused").is_some()
                        || payload.get("replica_absent").is_some()
                        || payload.get("client_instruction").is_some()
                        || payload.get("session_created").is_some()
                    {
                        // 降级 / 外部暂停由顶栏芯片表达；内部下发指令、会话元数据不占时间线。
                    } else {
                        rows.push(TimelineRow::Instruction(compact(&payload.to_string())));
                    }
                }
            }
        }

        let metrics = replay
            .records
            .iter()
            .rev()
            .find_map(|record| record.metrics)
            .unwrap_or_else(|| derive_metrics(&replay.records));

        // 降级与外部暂停属于「本回合」状态：下一条用户文本自然清掉。
        // goose 把工具结果也写成 UserMessage（文本为空），不能拿它当作新回合起点，
        // 否则降级/暂停芯片会在同一回合的工具结果之后提前消失。
        let turn_start = replay
            .records
            .iter()
            .rposition(|record| {
                record.kind == RecordKind::UserMessage && !first_text(&record.payload).is_empty()
            })
            .map(|index| index + 1)
            .unwrap_or(0);
        let mut degraded = None;
        let mut external_paused = None;
        let mut replica_absent = false;
        for record in &replay.records[turn_start..] {
            if record.payload.get("replica_absent").is_some() {
                replica_absent = true;
            }
            if let Some(fallback) = record.payload.get("provider_fallback") {
                let to = fallback["to"].as_str().unwrap_or("本地模型");
                let reason = fallback["reason"].as_str().unwrap_or("主模型不可用");
                degraded = Some(format!("降级到 {to}（{}）", fallback_reason_label(reason)));
            }
            if record.payload.get("external_paused").is_some() {
                external_paused = Some("coordinator 不可达 · 外部操作已暂停".to_owned());
            }
        }

        let driver = replay
            .records
            .iter()
            .rev()
            .filter(|r| r.kind == RecordKind::EpochBarrier)
            .find_map(|r| r.payload["driver"].as_str().map(str::to_owned));
        SessionProjection {
            rows,
            metrics,
            degraded,
            external_paused,
            driver,
            replica_absent,
        }
    }

    /// 通过唯一执行器新建会话；会话目录、`.workspace` 种子和父会话元数据
    /// 都由执行器按统一约定写入。
    pub fn create_session(
        &self,
        title: &str,
        workspace: &std::path::Path,
        agent: Option<&str>,
    ) -> Result<SessionSummary> {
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
            OperationResult::Err(error) => Err(anyhow!(describe_op_error(&error))),
        }
    }

    /// 通过执行器启动（或续跑）一个回合；子进程由执行器持有，不阻塞 UI。
    pub fn start(
        &self,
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
            OperationResult::Ok(OpOutput::MessageAccepted { .. }) => Ok(()),
            OperationResult::Ok(other) => Err(anyhow!("发送消息返回了意外结果: {other:?}")),
            OperationResult::Err(error) => Err(anyhow!(describe_op_error(&error))),
        }
    }

    /// Ctrl+. 停止：执行器先 SIGINT，15 秒不退才强杀。调用方放在后台线程，
    /// 避免阻塞渲染；日志已提交的步骤不会重复。
    pub fn stop_session(&self, session: &str) -> Result<StopReport> {
        let request = OperationRequest {
            request_id: next_request_id("gui-stop"),
            actor: Actor::Human,
            op: Operation::StopTurn {
                session_id: session.to_owned(),
            },
        };
        match self.execute(request) {
            OperationResult::Ok(OpOutput::TurnStopping {
                session_id,
                graceful,
                forced,
                had_active_turn,
            }) => Ok(StopReport {
                session_id,
                graceful,
                forced,
                had_active_turn,
            }),
            OperationResult::Ok(other) => Err(anyhow!("停止回合返回了意外结果: {other:?}")),
            OperationResult::Err(error) => Err(anyhow!(describe_op_error(&error))),
        }
    }

    /// 丢弃分叉会话：走统一执行器的 `DiscardFork`（只能由人执行）。
    pub fn discard_fork(&self, session: &str) -> Result<String> {
        let request = OperationRequest {
            request_id: next_request_id("gui-discard"),
            actor: Actor::Human,
            op: Operation::DiscardFork {
                session_id: session.to_owned(),
            },
        };
        match self.execute(request) {
            OperationResult::Ok(OpOutput::ForkDiscarded { moved_to, .. }) => Ok(moved_to),
            OperationResult::Ok(other) => Err(anyhow!("丢弃分叉返回了意外结果: {other:?}")),
            OperationResult::Err(error) => Err(anyhow!(describe_op_error(&error))),
        }
    }

    /// 批准 / 拒绝走统一执行器：保存规则、写决定记录、幂等与权限判断都在那里。
    pub fn decide(&self, session: &str, intent_key: &str, decision: Decision) -> Result<u64> {
        let request = OperationRequest {
            request_id: next_request_id("gui-decide"),
            actor: Actor::Human,
            op: Operation::Decide {
                session_id: session.to_owned(),
                intent_key: intent_key.to_owned(),
                decision,
            },
        };
        match self.execute(request) {
            OperationResult::Ok(OpOutput::DecisionRecorded { seq, .. }) => Ok(seq),
            OperationResult::Ok(other) => Err(anyhow!("批准/拒绝返回了意外结果: {other:?}")),
            OperationResult::Err(error) => Err(anyhow!(describe_op_error(&error))),
        }
    }
}

fn apply_permission_decision(rows: &mut [TimelineRow], decision: &Value) {
    let intent_key = decision["intent_key"].as_str().unwrap_or_default();
    let action = decision["action"].as_str().unwrap_or("*");
    let resource = resource_text(&decision["resources"]);
    // `Decision` 以 tag=decision 序列化，嵌套后是对象；兼容直接的字符串形式。
    let approved = decision["decision"].as_str() == Some("approve")
        || decision["decision"]["decision"].as_str() == Some("approve");
    let status = if approved { "已批准" } else { "已拒绝" };
    for row in rows.iter_mut().rev() {
        if let TimelineRow::Permission {
            status: slot,
            action: row_action,
            resource: row_resource,
            intent_key: row_key,
            ..
        } = row
        {
            let same_key = !intent_key.is_empty() && row_key.as_deref() == Some(intent_key);
            if same_key || (row_action == action && row_resource == &resource) {
                *slot = status.to_owned();
                return;
            }
        }
    }
}

fn tool_result_summary(result: &Value, name: &str) -> (String, Option<String>) {
    if let Some(error) = result.get("error") {
        return tool_error_summary(error, name);
    }
    if let Some(bytes) = result["bytes"].as_u64() {
        return (format!("{bytes} bytes"), None);
    }
    if result["external"].as_bool().unwrap_or(false) {
        return ("已完成".into(), None);
    }
    if let Some(path) = result["path"].as_str() {
        return (format!("ok · {path}"), None);
    }
    let text = compact(&result.to_string());
    if text.is_empty() || text == "null" || text == "{}" {
        ("完成".into(), None)
    } else {
        (text, None)
    }
}

fn tool_error_summary(error: &Value, fallback_name: &str) -> (String, Option<String>) {
    let kind = error["kind"].as_str().unwrap_or("error");
    let name = error["tool"].as_str().unwrap_or(fallback_name);
    let message = match kind {
        "timeout" => format!(
            "⏱ {name} 超时 {} · 会话继续",
            short_duration(error["after_ms"].as_u64().unwrap_or(0))
        ),
        "cancelled" => format!("⏹ {name} 已取消 · 会话继续"),
        "needs_human" => {
            let reason = error["reason"].as_str().unwrap_or("需要人处理");
            format!("⚠ {name} 未执行 · {reason}")
        }
        _ => {
            let hint = error["hint"]
                .as_str()
                .or_else(|| error["reason"].as_str())
                .unwrap_or("工具执行失败");
            format!("⚠ {name} 失败 · {hint}")
        }
    };
    (compact(&message), Some(kind.to_owned()))
}

fn short_duration(ms: u64) -> String {
    if ms >= 1_000 && ms % 1_000 == 0 {
        format!("{}s", ms / 1_000)
    } else if ms >= 1_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        format!("{ms}ms")
    }
}

fn fallback_reason_label(reason: &str) -> &str {
    match reason {
        "timeout" => "主模型超时",
        "network" => "主模型不可达",
        "server_error" => "主模型 5xx",
        "rate_limit" => "主模型限流",
        "credits_exhausted" => "主模型额度用尽",
        other => other,
    }
}

fn derive_metrics(records: &[jita_protocol::Record]) -> TaskMetrics {
    let first_user = records
        .iter()
        .find(|record| record.kind == RecordKind::UserMessage)
        .map(|record| record.ts_unix_ms);
    let ended = records.last().map(|record| record.ts_unix_ms);
    TaskMetrics {
        model_round_trips: records
            .iter()
            .filter(|record| record.kind == RecordKind::AssistantMessage)
            .count() as u64,
        tool_calls: records
            .iter()
            .filter(|record| record.kind == RecordKind::ToolResult)
            .count() as u64,
        task_duration_ms: first_user
            .zip(ended)
            .map(|(start, end)| end.saturating_sub(start))
            .unwrap_or(0),
        ..TaskMetrics::default()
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

fn resource_text(value: &Value) -> String {
    value
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(",")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "*".into())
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
