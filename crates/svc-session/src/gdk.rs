//! goose GDK 适配层（文档 01「为什么用 goose-agent」）。
//!
//! - 实现 `SessionLoader` / `EffectHandler`，背后是我们带 seq 和 epoch 的会话日志。
//!   状态机每走一步都 `load()` 一次，内存里不缓存 —— 另一台机器拿到同一份日志
//!   就能从同一个位置接着走。
//! - 会话日志外层格式自己定义，goose 的 `Message` 只是记录里 `payload` 的内容。
//! - 工具经 `ToolOperation::with_provider` 接入：`call()` 里先写意图记录、执行、
//!   再写完成记录；已有完成记录的 `request_id` 直接回放结果，绝不重复执行。
//! - 接管时不走 GDK 的 `finalize()` 取消流程（它会把未完成的工具调用标成
//!   "被中断"），而是重启后直接从日志 `load()`，让未完成的调用按重做规则处理。
//!
//! M0 用 `ScriptedInference` 代替真实模型推理（不需要 API key）；接真实 provider
//! 时替换这个 step 即可，会话日志格式不用迁移。

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use goose_agent::{
    machine::{EffectHandler, MachineSession, SessionLoader, StateMachine, Step},
    operation::{
        ConversationEffect, Emitter, Inference, InferenceInput, Operation, OperationResult,
        applied, yielded,
    },
    tool::{ToolOperation, ToolProvider},
};
use goose_provider_types::conversation::{
    Conversation,
    message::{Message, MessageContent},
};
use jita_protocol::{Record, RecordKind, SideEffectClass, TaskMetrics};
use rmcp::model::{CallToolRequestParams, CallToolResult, ErrorData, JsonObject, Role, Tool};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
pub use tokio_util::sync::CancellationToken;

use crate::agent::{M0Config, log_path};
use crate::agent_runtime::AgentRuntime;
use jita_agent::hooks::HookEvent;
use jita_core::browser::{BrowserManager, DEFAULT_POOL_KEY};
use jita_core::checkpoint::Checkpointer;
use jita_core::container::ContainerSession;
use jita_core::coordinator::DriverLease;
use jita_core::recovery;
use jita_core::session_log::{self, SessionLog};
use jita_core::side_effect::LeaseGuard;

/// GDK 的 `MachineSession`：会话状态完全来自日志重放。
pub struct HarnessSession {
    pub id: String,
    pub conversation: Conversation,
}

impl MachineSession for HarnessSession {
    fn id(&self) -> &str {
        &self.id
    }
    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.conversation)
    }
}

/// 增量解析缓存：只反序列化上次 `load` 之后新增的记录。
/// 缓存的是「解析结果」而非 agent 状态，重启后重建，持久化日志仍是唯一真相。
#[derive(Default)]
pub struct MessageCache {
    parsed: usize,
    messages: Vec<Message>,
}

/// 单回合指标累加器；provider 与工具执行共同写入，最后快照进会话日志。
#[derive(Debug, Default)]
pub struct TurnMetrics {
    model_round_trips: AtomicU64,
    model_duration_us: AtomicU64,
    tool_calls: AtomicU64,
    tool_duration_us: AtomicU64,
}

impl TurnMetrics {
    /// 用端点实际发出的 HTTP 请求数覆盖（goose 内部重试也计入）。
    pub fn set_model_round_trips(&self, n: u64) {
        self.model_round_trips.store(n, Ordering::Relaxed);
    }

    pub fn record_model_duration(&self, elapsed: Duration) {
        self.model_duration_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }

    pub fn record_tool(&self, elapsed: Duration) {
        self.tool_calls.fetch_add(1, Ordering::Relaxed);
        self.tool_duration_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }

    /// 从首条用户消息算到当前时刻；旧日志没有快照时 status 也能得到总耗时。
    pub fn snapshot(&self, records: &[Record]) -> TaskMetrics {
        let now = session_log::now_ms();
        let started = records
            .iter()
            .find(|r| r.kind == RecordKind::UserMessage)
            .map(|r| r.ts_unix_ms)
            .unwrap_or(now);
        TaskMetrics {
            model_round_trips: self.model_round_trips.load(Ordering::Relaxed),
            model_duration_ms: self.model_duration_us.load(Ordering::Relaxed) / 1_000,
            tool_calls: self.tool_calls.load(Ordering::Relaxed),
            tool_duration_ms: self.tool_duration_us.load(Ordering::Relaxed) / 1_000,
            task_duration_ms: now.saturating_sub(started),
        }
    }
}

/// `SessionLoader` + `EffectHandler` 的运行时，持有唯一的 `SessionLog` 写者。
pub struct HarnessRuntime {
    pub log: Mutex<SessionLog>,
    pub cache: Mutex<MessageCache>,
    pub log_path: PathBuf,
    pub workspace: PathBuf,
    /// M1 起启用：每次工具调用后打 git tree 检查点
    pub checkpointer: Option<Checkpointer>,
    /// M1：工具经 podman exec 在容器里执行
    pub container: Option<ContainerSession>,
    /// M1：经 CDP 导出/导入浏览器登录状态
    pub browser: Option<BrowserManager>,
    /// 文档 15：agent 定义、权限、工具、skills 的运行时
    pub agent: Arc<AgentRuntime>,
    /// 文档 02/13：外部副作用闸门读取的租约（单机本地 / coordinator 降级）。
    pub external_lease: LeaseGuard,
    /// 多机时的热备确认进度；外部副作用执行前要求至少一个热备确认了意图记录
    pub replica: Option<Arc<jita_core::repl_live::ReplicaAck>>,
    /// 本回合指标（模型调用由 ProviderInference 写，工具由下面 call 写）。
    pub metrics: Arc<TurnMetrics>,
}

#[async_trait]
impl SessionLoader<HarnessSession> for HarnessRuntime {
    async fn load(&self, session_id: &str) -> Result<HarnessSession> {
        // GDK 状态机每步都 load 一次；用内存镜像 + 增量解析避免 O(n²)。
        // 注意：这里必须返回完整历史——状态机的 ScriptedInference / 恢复逻辑
        // 依赖 conversation 里的 tool_request 计数推进步骤，不能在此折叠。
        // 自动压缩放在 provider 请求边界（ProviderInference::infer），
        // 只影响「发给模型的 messages」，不动状态机语义（文档 15 阶段 I）。
        let messages = {
            let log = self.log.lock().unwrap();
            let mut cache = self.cache.lock().unwrap();
            for r in log.records().iter().skip(cache.parsed) {
                if matches!(r.kind, RecordKind::UserMessage | RecordKind::AssistantMessage) {
                    cache.messages.push(
                        serde_json::from_value::<Message>(r.payload.clone())
                            .with_context(|| format!("seq {} 的消息无法反序列化", r.seq))?,
                    );
                }
            }
            cache.parsed = log.records().len();
            cache.messages.clone()
        };
        Ok(HarnessSession {
            id: session_id.to_owned(),
            conversation: Conversation::new_unvalidated(messages),
        })
    }
}

#[async_trait]
impl EffectHandler<HarnessSession, ConversationEffect> for HarnessRuntime {
    async fn apply_effects(
        &self,
        _session: &HarnessSession,
        effects: &mut [ConversationEffect],
        _emit: &Emitter,
    ) -> Result<()> {
        let mut log = self.log.lock().unwrap();
        for effect in effects.iter() {
            match effect {
                ConversationEffect::AppendMessage(message) => {
                    let kind = match message.role {
                        Role::User => RecordKind::UserMessage,
                        Role::Assistant => RecordKind::AssistantMessage,
                    };
                    let metrics = self.metrics.snapshot(log.records());
                    log.append(kind, serde_json::to_value(message)?, |r| {
                        r.metrics = Some(metrics);
                    })?;
                    // 文档 15 阶段 I：域化 hooks（message 域）
                    self.agent.fire_hook(&HookEvent::MessageUpdated {
                        role: match message.role {
                            Role::User => "user".into(),
                            Role::Assistant => "assistant".into(),
                        },
                    });
                }
                // M0 的脚本循环只产生 AppendMessage；其余变体必须显式报错，
                // 不能静默丢掉状态。
                _ => bail!("尚未支持的 ConversationEffect 变体（需要 M1+）"),
            }
        }
        Ok(())
    }
}

/// 工具 provider：外部副作用的意图/完成记录在这里落进同一个会话日志。
pub struct HarnessToolProvider {
    pub runtime: Arc<HarnessRuntime>,
}

/// 工具调用的默认截止时间（文档 00「可靠」）。
const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(120);

/// `timeout_ms` 优先；shell 的 `timeout` 参数是秒，其次；再读环境变量。
fn tool_deadline(tool: &str, args: &Value) -> Duration {
    let from_args = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .or_else(|| {
            matches!(tool, "shell" | "bash")
                .then(|| args.get("timeout").and_then(Value::as_u64))
                .flatten()
                .map(|seconds| seconds.saturating_mul(1000))
        });
    let from_env = std::env::var("JITA_TOOL_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok());
    from_args
        .or(from_env)
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_TOOL_TIMEOUT)
}

fn structured_tool_error(kind: &str, tool: &str, after_ms: u64, hint: String) -> Value {
    json!({
        "error": {
            "kind": kind,
            "tool": tool,
            "after_ms": after_ms,
            "hint": hint,
        }
    })
}

/// 工具的实际执行体；放到阻塞线程里跑，调用方负责截止时间与取消。
/// 分支顺序与副作用语义保持原样：外部副作用 → 容器写文件 → jita-agent 注册表。
fn execute_tool_sync(
    runtime: &HarnessRuntime,
    tool_name: &str,
    args: &Value,
    home: &Path,
    allow_external: bool,
    idempotency_key: &str,
    command: &str,
) -> Result<Value, ErrorData> {
    if matches!(tool_name, "external_push" | "send_message") {
        let dir = runtime
            .log_path
            .parent()
            .unwrap_or_else(|| Path::new("."));
        let remote = jita_core::side_effect::RemoteState::for_dir(dir);
        let op = if tool_name == "external_push" { "push" } else { "message" };
        remote
            .execute(op, idempotency_key)
            .map_err(|e| ErrorData::internal_error(format!("external side effect: {e}"), None))?;
        Ok(json!({
            "command": command,
            "idempotency_key": idempotency_key,
            "external": true,
        }))
    } else if tool_name == "write_file" && runtime.container.is_some() {
        // M1：容器执行保留原有语义（intent_key 等参数不变）。
        // 阶段 K：容器 exec_write_file 不走 safe_path，这里补一道越界拦截。
        let c = runtime.container.as_ref().unwrap();
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ErrorData::invalid_params("write_file: missing `path`", None))?;
        if jita_agent::permission::external_directory(path, &runtime.workspace, home).is_some()
            && !allow_external
        {
            return Err(ErrorData::internal_error(
                format!("路径 {path} 越出工作区，需要 external_directory 权限"),
                None,
            ));
        }
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| ErrorData::invalid_params("write_file: missing `content`", None))?;
        c.exec_write_file(path, content)
            .map_err(|e| ErrorData::internal_error(format!("container tool: {e}"), None))?;
        Ok(json!({ "path": path, "bytes": content.len() }))
    } else {
        // 文档 15：统一走 jita-agent 的工具注册表（24 个工具 + 别名）
        let session_dir = runtime
            .log_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let ctx = runtime
            .agent
            .tool_context(
                runtime.workspace.clone(),
                &runtime.agent.agent_id,
                session_dir,
            )
            .with_external(allow_external);
        let result = runtime
            .agent
            .tools
            .execute(tool_name, args, &ctx)
            .map_err(|e| ErrorData::internal_error(format!("tool {tool_name}: {e}"), None))?;
        Ok(result.structured)
    }
}

#[async_trait]
impl ToolProvider<HarnessSession> for HarnessToolProvider {
    async fn tools(&self, _session: &HarnessSession) -> Result<Vec<Tool>> {
        // 文档 15：工具清单来自 jita-agent 的 Registry，并按当前 agent 的权限过滤。
        // 保留 write_file 别名（既有会话日志与验收依赖它）与 jita 的两个外部副作用工具。
        let mut out = Vec::new();
        for d in self.runtime.agent.descriptors() {
            let schema: JsonObject = serde_json::from_value(d.schema)?;
            out.push(Tool::new(d.name, d.description, Arc::new(schema)));
        }
        let external_schema: JsonObject = serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "idempotency_key": {"type": "string"}
            },
            "required": ["command"]
        }))?;
        // 文档 02：外部工具也套同一套意图/完成记录与重做规则
        out.push(Tool::new(
            "external_push",
            "git push / 建 PR（外部可核对，带幂等键）",
            Arc::new(external_schema.clone()),
        ));
        out.push(Tool::new(
            "send_message",
            "发消息 / 第三方 API（外部不可核对，不自动重做）",
            Arc::new(external_schema),
        ));
        Ok(out)
    }

    async fn call(
        &self,
        _session: &HarnessSession,
        request_id: &str,
        call: CallToolRequestParams,
        emit: &Emitter,
    ) -> Result<CallToolResult, ErrorData> {
        // 幂等的两层保护（文档 02「先记下要做什么，再去做」）：
        //   - 有完成记录：直接回放结果，工具绝不重跑；
        //   - 只有意图记录：复用它，不再写第二条意图，接着执行并补完成记录。
        // 这样 kill -9 落在「意图写完、结果未写」时也不会产生重复记录。
        let (done, has_intent) = {
            let log = self.runtime.log.lock().unwrap();
            let mut done = None;
            let mut has_intent = false;
            for r in log.records() {
                if r.intent_key.as_deref() == Some(request_id) {
                    match r.kind {
                        RecordKind::ToolResult => {
                            done = Some(
                                r.payload
                                    .get("result")
                                    .cloned()
                                    .unwrap_or_else(|| json!({})),
                            );
                        }
                        RecordKind::ToolIntent => has_intent = true,
                        _ => {}
                    }
                }
            }
            (done, has_intent)
        };
        if let Some(result) = done {
            return Ok(CallToolResult::structured(result));
        }
        let tool_started = Instant::now();

        let mut args: Value = serde_json::to_value(call.arguments.unwrap_or_default())
            .map_err(|e| ErrorData::invalid_params(format!("args: {e}"), None))?;
        if let Some(obj) = args.as_object_mut() {
            obj.insert("intent_key".into(), Value::String(request_id.to_owned()));
        }

        // 文档 02：外部工具带正确的 side_effect 分类与幂等键，恢复时
        // recover_all 才能按「先核对 / 不自动重做」处理被打断的调用。
        let tool_name = call.name.as_ref();
        // 文档 15 阶段 F：hooks 运行时（对齐 opencode tool.execute.before）。
        let mut hook_feedback: Vec<String> = self.runtime.agent.fire_hook(&HookEvent::ToolBefore {
            name: tool_name.to_owned(),
        });
        let idempotency_key = args
            .get("idempotency_key")
            .and_then(Value::as_str)
            .unwrap_or(request_id)
            .to_owned();
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or(tool_name)
            .to_owned();
        let side_effect = match tool_name {
            "external_push" => SideEffectClass::ExternalVerifiable,
            "send_message" => SideEffectClass::ExternalUnverifiable,
            _ => SideEffectClass::Internal,
        };
        // 文档 15 阶段 K：external_directory 权限动作（访问工作区外路径需批准）。
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let mut allow_external = false;

        // 文档 15：权限闸门（agent 规则 + 用户保存的「总是允许」规则）。
        // 外部副作用工具沿用文档 02 的规则，不走 agent 权限。
        if !matches!(tool_name, "external_push" | "send_message") {
            let mut action = self
                .runtime
                .agent
                .tools
                .get(tool_name)
                .map(|t| t.action().to_owned())
                .unwrap_or_else(|| tool_name.to_owned());
            // 与工具内 safe_path 一致：filePath 优先。
            let mut resource = args
                .get("filePath")
                .or_else(|| args.get("path"))
                .and_then(Value::as_str)
                .unwrap_or("*")
                .to_owned();
            // 路径越出工作区 → 改用 external_directory 动作询问（对齐
            // opencode `core/permission.ts` 的 pathActions）。相对路径在工作区内，
            // 不触发；因此 M0–M5 脚本模式零回归。
            if let Some(dir) = jita_agent::permission::external_directory(
                &resource,
                &self.runtime.workspace,
                &home,
            ) {
                action = "external_directory".to_owned();
                resource = dir;
            }
            // 文档 15 阶段 P：环境变量存在即表示「无人可批准」，值不再具有
            // allow=全局放行 / deny=拒绝 的差别；仍是 ask 的操作统一 needs_human，
            // 用户持久化的 always allow 已在 gate 里生效，不受影响。
            let unattended: Option<jita_agent::permission::Ruleset> =
                jita_agent::permission::PermissionGate::unattended_requested().then(Vec::new);
            let gate = self.runtime.agent.permission_gate.lock().unwrap();
            // 结构化拒绝（对齐 opencode BlockedError.rules/reason），供日志重放。
            let blocked = gate
                .assert_not_denied(&action, &[resource.clone()])
                .err();
            let decision = gate.ask_with_unattended(
                &action,
                &[resource.clone()],
                &format!("允许 {action} {resource}？"),
                unattended.as_ref(),
            );
            drop(gate);
            match decision {
                jita_agent::Decision::Allow => {
                    allow_external = action == "external_directory";
                }
                jita_agent::Decision::Deny => {
                    // 拒绝也写进日志，替补后能重放「为什么没执行」。
                    // 文档 15 阶段 P：附带结构化 Blocked（命中的 deny 规则 + reason），
                    // 对齐 opencode BlockedError.rules/reason。
                    let mut payload = json!({
                        "permission_denied": {
                            "tool": tool_name,
                            "action": action,
                            "resource": resource,
                            "agent": self.runtime.agent.agent_id,
                        }
                    });
                    if let Some(b) = &blocked {
                        payload["permission_denied"]["rules"] = json!(b.rules);
                        payload["permission_denied"]["reason"] = json!(b.reason);
                    }
                    let mut log = self.runtime.log.lock().unwrap();
                    log.append(RecordKind::ClientInstruction, payload, |_| {})
                    .map_err(|e| ErrorData::internal_error(format!("permission: {e}"), None))?;
                    return Err(ErrorData::internal_error(
                        format!("agent {} 拒绝执行 {tool_name}", self.runtime.agent.agent_id),
                        None,
                    ));
                }
                jita_agent::Decision::Ask(req) => {
                    // 文档 15 阶段 F：hooks 运行时（permission.ask）
                    hook_feedback.extend(self.runtime.agent.fire_hook(
                        &HookEvent::PermissionAsked {
                            action: action.clone(),
                            resource: resource.clone(),
                        },
                    ));
                    self.runtime.agent.pending.lock().unwrap().push(req.clone());
                    // 待批准也写进日志，替补后可重放
                    let mut payload = json!({
                        "permission": {
                            "id": req.id,
                            "action": req.action,
                            "resources": req.resources,
                            "message": req.message,
                        }
                    });
                    if self.runtime.agent.hooks_to_log && !hook_feedback.is_empty() {
                        payload["hook_feedback"] = json!(hook_feedback);
                    }
                    let mut log = self.runtime.log.lock().unwrap();
                    log.append(RecordKind::ClientInstruction, payload, |_| {})
                    .map_err(|e| ErrorData::internal_error(format!("permission: {e}"), None))?;
                    return Err(ErrorData::internal_error(
                        format!("等待用户批准：{} {}", req.action, req.resources.join(",")),
                        None,
                    ));
                }
                jita_agent::Decision::NeedsHuman(req) => {
                    // 无人值守：属于必须由人批准的操作，不执行也不挂住。
                    // 结构化记录让替补/客户端能看到「为什么没执行」。
                    let payload = json!({
                        "needs_human": {
                            "tool": tool_name,
                            "action": req.action,
                            "resources": req.resources,
                            "message": req.message,
                            "agent": self.runtime.agent.agent_id,
                        }
                    });
                    let mut log = self.runtime.log.lock().unwrap();
                    log.append(RecordKind::ClientInstruction, payload, |_| {})
                        .map_err(|e| ErrorData::internal_error(format!("permission: {e}"), None))?;
                    return Err(ErrorData::internal_error(
                        json!({
                            "error": {
                                "kind": "needs_human",
                                "reason": "无人值守：该操作必须由人批准，已暂停",
                                "action": req.action,
                                "resources": req.resources,
                            }
                        })
                        .to_string(),
                        None,
                    ));
                }
            }
        }

        // 文档 02/13：外部副作用必须在**写意图之前**先查租约与无人值守批准。
        // 暂停时不留下外部意图，避免重启后的恢复流程把暂停中的操作重做一遍；
        // 内部工作不受影响，照常继续。
        if matches!(tool_name, "external_push" | "send_message") {
            let log_epoch = self.runtime.log.lock().unwrap().epoch();
            if let Err(pause) = self.runtime.external_lease.check(log_epoch) {
                let payload = json!({
                    "external_paused": {
                        "tool": tool_name,
                        "kind": pause.kind(),
                        "reason": pause.reason(),
                    }
                });
                self.runtime
                    .log
                    .lock()
                    .unwrap()
                    .append(RecordKind::ClientInstruction, payload, |_| {})
                    .map_err(|e| ErrorData::internal_error(format!("gate: {e}"), None))?;
                return Err(ErrorData::internal_error(pause.to_json().to_string(), None));
            }
            // 无人值守时外部副作用属于必须由人批准的操作；只有用户曾以
            // `always` 持久化 allow 规则才放行。
            if jita_agent::permission::PermissionGate::unattended_requested() {
                let approved = {
                    let gate = self.runtime.agent.permission_gate.lock().unwrap();
                    gate.saved_allows(tool_name, "*")
                        || gate.saved_allows("external_side_effect", "*")
                };
                if !approved {
                    let payload = json!({
                        "needs_human": {
                            "tool": tool_name,
                            "kind": "needs_human",
                            "reason": "无人值守：外部副作用必须由人批准，已暂停",
                        }
                    });
                    self.runtime
                        .log
                        .lock()
                        .unwrap()
                        .append(RecordKind::ClientInstruction, payload, |_| {})
                        .map_err(|e| ErrorData::internal_error(format!("permission: {e}"), None))?;
                    return Err(ErrorData::internal_error(
                        json!({
                            "error": {
                                "kind": "needs_human",
                                "reason": "无人值守：外部副作用必须由人批准，已暂停",
                                "tool": tool_name,
                            }
                        })
                        .to_string(),
                        None,
                    ));
                }
            }
        }

        if !has_intent {
            let mut log = self.runtime.log.lock().unwrap();
            log.append(
                RecordKind::ToolIntent,
                json!({
                    "tool": tool_name,
                    "args": args,
                    "command": command,
                    "idempotency_key": idempotency_key,
                }),
                |r| {
                    r.intent_key = Some(request_id.to_owned());
                    r.side_effect = Some(side_effect);
                },
            )
            .map_err(|e| ErrorData::internal_error(format!("intent: {e}"), None))?;
        }

        // 文档 02「副本确认」：外部副作用执行前，至少一个在线热备已确认收到这条
        // 意图。这样替补后它既不会丢，也不会被当成没做过而重做。确认不到时写成
        // 结构化完成记录（不执行），恢复时不会重做；没有热备在线时照常执行。
        let replica_blocked = if matches!(tool_name, "external_push" | "send_message") {
            match &self.runtime.replica {
                Some(ack) => {
                    let seq = self.runtime.log.lock().unwrap().next_seq().saturating_sub(1);
                    let blocked = !ack.wait_acked(seq, Duration::from_secs(10)).await;
                    if !blocked && !ack.peers_online() {
                        // 文档 02：没有热备在线时照常执行，但要让客户端提示「当前没有副本」
                        self.runtime
                            .log
                            .lock()
                            .unwrap()
                            .append(
                                RecordKind::ClientInstruction,
                                json!({ "replica_absent": { "tool": tool_name } }),
                                |_| {},
                            )
                            .map_err(|e| ErrorData::internal_error(format!("gate: {e}"), None))?;
                    }
                    blocked
                }
                None => false,
            }
        } else {
            false
        };

        // 文档 00「可靠」：每个工具调用都有截止时间。同步工具放到阻塞线程池，
        // 超时/取消后不再等它返回；超时结果写成结构化完成记录，状态机继续。
        // 工具可以用 `timeout_ms` 声明自己的截止时间（shell 的 `timeout` 秒也认），
        // 否则用 JITA_TOOL_TIMEOUT_MS，仍没有则 120s。
        let started = std::time::Instant::now();
        let deadline = tool_deadline(tool_name, &args);
        let runtime = self.runtime.clone();
        let tool_name_exec = tool_name.to_owned();
        let mut args_exec = args.clone();
        // shell 在阻塞线程里自己计时并杀整个进程组。外层截止时间到了只是「不再等」，
        // 阻塞线程拿不到取消信号；如果 shell 自己的 timeout 更长，agent-run 退出后
        // 子进程会成为孤儿（kwin 验收里发现残留的 `sleep 3600`）。所以把外层截止
        // 时间向下传给 shell，让两边同时到期，并给它一小段宽限去杀进程组。
        let is_shell = matches!(tool_name, "shell" | "bash");
        if is_shell {
            let secs = deadline.as_millis().div_ceil(1000).max(1) as u64;
            if let Some(obj) = args_exec.as_object_mut() {
                obj.insert("timeout".into(), json!(secs));
            }
        }
        let wait = if is_shell { deadline + Duration::from_secs(2) } else { deadline };
        let home_exec = home.clone();
        let idempotency_key_exec = idempotency_key.clone();
        let command_exec = command.clone();
        let out = if replica_blocked {
            structured_tool_error(
                "replica_not_acked",
                tool_name,
                started.elapsed().as_millis() as u64,
                format!("没有热备确认意图记录，{tool_name} 未执行；可稍后重试"),
            )
        } else if emit.cancel_token().is_cancelled() {
            structured_tool_error(
                "cancelled",
                tool_name,
                started.elapsed().as_millis() as u64,
                format!("工具调用被取消：{tool_name} 未执行；会话按停止回合处理"),
            )
        } else {
            let handle = tokio::task::spawn_blocking(move || {
                execute_tool_sync(
                    &runtime,
                    &tool_name_exec,
                    &args_exec,
                    &home_exec,
                    allow_external,
                    &idempotency_key_exec,
                    &command_exec,
                )
            });
            tokio::select! {
                biased;
                joined = tokio::time::timeout(wait, handle) => match joined {
                    Ok(Ok(Ok(value))) => value,
                    Ok(Ok(Err(error))) => return Err(error),
                    Ok(Err(error)) => {
                        return Err(ErrorData::internal_error(
                            format!("tool {tool_name} 执行任务失败：{error}"),
                            None,
                        ));
                    }
                    Err(_) => structured_tool_error(
                        "timeout",
                        tool_name,
                        started.elapsed().as_millis() as u64,
                        format!(
                            "工具不可用：{tool_name} 在 {}ms 内未返回，已停止等待；会话继续",
                            deadline.as_millis()
                        ),
                    ),
                },
                _ = emit.cancel_token().cancelled() => {
                    // 停止回合：阻塞线程收不到取消，直接杀掉正在跑的 shell 进程组。
                    jita_agent::tools::shell::kill_running_groups();
                    structured_tool_error(
                        "cancelled",
                        tool_name,
                        started.elapsed().as_millis() as u64,
                        format!("工具调用被取消：{tool_name} 已停止等待；会话按停止回合处理"),
                    )
                }
            }
        };

        // 文档 02：工具返回后、结果提交之前打工作区快照，hash T 与结果
        // 写进同一个会话批次，一次落盘天然原子。
        let workspace_hash = match &self.runtime.checkpointer {
            Some(cp) => Some(
                cp.snapshot()
                    .map_err(|e| ErrorData::internal_error(format!("snapshot: {e}"), None))?,
            ),
            None => None,
        };
        // 文档 03：同一批次里再写浏览器状态 hash B（cookie 就是登录凭据）。
        let browser_hash = match &self.runtime.browser {
            Some(bm) => Some(bm.checkpoint().map_err(|e| {
                ErrorData::internal_error(format!("browser checkpoint: {e}"), None)
            })?),
            None => None,
        };

        {
            let mut log = self.runtime.log.lock().unwrap();
            self.runtime.metrics.record_tool(tool_started.elapsed());
            let metrics = self.runtime.metrics.snapshot(log.records());
            log.append(RecordKind::ToolResult, json!({ "result": out }), |r| {
                r.intent_key = Some(request_id.to_owned());
                r.workspace = workspace_hash;
                r.browser = browser_hash;
                r.metrics = Some(metrics);
            })
            .map_err(|e| ErrorData::internal_error(format!("result: {e}"), None))?;
        }
        // 文档 15 阶段 F：hooks 运行时（tool.execute.after）+ 反馈写进会话日志。
        // 默认 hooks_to_log=false，不新增记录，M0–M5 的 final_seq 断言不受影响；
        // JITA_AGENT_HOOKS=1 时把反馈作为 ClientInstruction 落盘，可在 tui/replay 里看到。
        hook_feedback.extend(self.runtime.agent.fire_hook(&HookEvent::ToolAfter {
            name: tool_name.to_owned(),
            output_len: out.to_string().len(),
        }));
        // 文档 15 阶段 I：域化 hooks（file / command / shell 域）。
        // DefaultHook 对这些事件不产生反馈，故默认不改变落盘记录；
        // hooks_to_log 时自定义 hook 的反馈会随 Compacted 一起可见。
        match tool_name {
            "write" | "write_file" | "edit" | "patch" => {
                let path = args
                    .get("path")
                    .or_else(|| args.get("filePath"))
                    .and_then(Value::as_str)
                    .unwrap_or("*");
                hook_feedback.extend(self.runtime.agent.fire_hook(&HookEvent::FileEdited {
                    path: path.to_owned(),
                }));
            }
            "shell" | "bash" => {
                hook_feedback.extend(self.runtime.agent.fire_hook(&HookEvent::ShellEnv {
                    command: command.clone(),
                    cwd: self.runtime.workspace.display().to_string(),
                }));
            }
            _ => {}
        }
        hook_feedback.extend(self.runtime.agent.fire_hook(&HookEvent::CommandExecuted {
            name: tool_name.to_owned(),
        }));
        if self.runtime.agent.hooks_to_log && !hook_feedback.is_empty() {
            let mut log = self.runtime.log.lock().unwrap();
            log.append(
                RecordKind::ClientInstruction,
                json!({ "hook": { "tool": tool_name, "feedback": hook_feedback } }),
                |_| {},
            )
            .map_err(|e| ErrorData::internal_error(format!("hook: {e}"), None))?;
        }
        Ok(CallToolResult::structured(out))
    }
}

/// M0 的确定性推理 step：按脚本产生工具调用，不依赖模型 API。
pub struct ScriptedInference {
    pub steps: usize,
    pub step_delay_ms: u64,
}

fn scripted_call(n: usize) -> (String, Value) {
    if n == 0 {
        if let Ok(tool) = std::env::var("JITA_SCRIPTED_TOOL") {
            if !tool.is_empty() {
                let args = std::env::var("JITA_SCRIPTED_ARGS")
                    .ok()
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_else(|| json!({}));
                return (tool, args);
            }
        }
    }
    (
        "write_file".to_owned(),
        json!({
            "path": format!("gdk-step-{n}.txt"),
            "content": format!("gdk step {n}\n"),
        }),
    )
}

fn tool_request_count(conversation: &Conversation) -> usize {
    conversation
        .messages()
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(MessageContent::as_tool_request)
        .count()
}

#[async_trait]
impl Operation<HarnessSession, ConversationEffect> for ScriptedInference {
    fn name(&self) -> &'static str {
        "scripted_inference"
    }
}

#[async_trait]
impl Inference<HarnessSession, ConversationEffect> for ScriptedInference {
    fn applies(&self, conversation: &Conversation) -> bool {
        tool_request_count(conversation) < self.steps
    }

    async fn infer(
        &self,
        _session: &HarnessSession,
        conversation: &Conversation,
        _input: InferenceInput,
        _emit: &Emitter,
    ) -> Result<OperationResult<ConversationEffect>> {
        let n = tool_request_count(conversation);
        if n >= self.steps {
            return yielded();
        }
        if self.step_delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.step_delay_ms)).await;
        }
        // 故障注入（M0 验收）：设置 JITA_SCRIPTED_TOOL / JITA_SCRIPTED_ARGS
        // 可让第一步调用真实工具（例如 `shell` 跑 `sleep 3600`），用于验证
        // 卡死工具在截止时间内返回结构化错误、会话继续。默认仍是 write_file。
        let (tool, args) = scripted_call(n);
        let params = CallToolRequestParams::new(tool)
            .with_arguments(serde_json::from_value(args)?);
        let message =
            Message::assistant().with_tool_request(format!("call-{n}"), Ok(params));
        applied(vec![ConversationEffect::AppendMessage(message)])
    }
}

#[derive(Debug, Clone, Default)]
pub struct GdkReport {
    pub recovered_records: usize,
    pub final_seq: u64,
    pub messages: usize,
    pub tool_calls: usize,
    /// 本回合模型 / 工具 / 任务总耗时指标。
    pub metrics: TaskMetrics,
    /// 文档 15 阶段 O：本次会话 HookBus 触发的事件日志（运行时触发的可见证据）
    pub hook_events: Vec<String>,
}

/// 新建取消令牌，传给 `run_gdk_with_cancel`；`cancel()` 即停止当前回合。
pub fn new_cancel_token() -> CancellationToken {
    CancellationToken::new()
}

/// 用 GDK 的 `StateMachine::run` 驱动 M0 循环。
pub async fn run_gdk(cfg: &M0Config) -> Result<GdkReport> {
    run_gdk_with_cancel_and_lease(cfg, CancellationToken::new(), None).await
}

/// 与 `run_gdk` 相同，但由调用方持有取消令牌；停止回合时取消令牌会让正在
/// 执行的工具调用尽快返回结构化 `cancelled` 结果（文档 00「可靠」）。
pub async fn run_gdk_with_cancel(
    cfg: &M0Config,
    cancel: CancellationToken,
) -> Result<GdkReport> {
    run_gdk_with_cancel_and_lease(cfg, cancel, None).await
}

/// 与 `run_gdk_with_cancel` 相同，并允许调用方注入真实的 `DriverLease`。
///
/// 依赖方向保持不变：`jita-session` 不知道 coordinator HTTP 客户端，只接收
/// `jita-core` 的租约对象。传 `None` 时退回单机本地仲裁，行为与旧入口一致。
pub async fn run_gdk_with_cancel_and_lease(
    cfg: &M0Config,
    cancel: CancellationToken,
    delivered_lease: Option<DriverLease>,
) -> Result<GdkReport> {
    std::fs::create_dir_all(&cfg.workspace)?;
    let path = log_path(&cfg.dir, &cfg.session_id);
    // 新日志的 epoch 必须与外部租约一致，否则闸门会按「租约无效」暂停外部操作。
    // 已有日志的 epoch 由 SessionLog::open 保留；调用方按 replay 的 epoch 构造租约。
    let default_epoch = match &delivered_lease {
        Some(lease) => lease.status().epoch,
        None => crate::single_device::local_epoch(&cfg.dir, &cfg.session_id)?,
    };
    let (log, rp) = SessionLog::open(&path, &cfg.session_id, default_epoch)?;
    let log_epoch = log.epoch();
    let recovered_records = rp.records.len();
    let plan = recovery::plan(&rp.records)?;

    let checkpointer = if cfg.checkpoints {
        Some(Checkpointer::new(&cfg.workspace, &cfg.dir)?)
    } else {
        None
    };
    // 接管（文档 02「还原」）：有被打断的调用时，先把工作区检出到最近
    // 检查点的 T，再让状态机从对应 seq 继续。没有未完成调用时工作区已与
    // 检查点一致，不必每次重启都全量解包。
    if !plan.pending.is_empty() {
        if let (Some(cp), Some((_seq, tree))) = (&checkpointer, &plan.last_checkpoint) {
            cp.restore(tree)?;
        }
    }

    // M1：一个会话对应一个容器；kill -9 后重启复用同一个容器。
    let container = if cfg.container {
        let c = ContainerSession::new(&cfg.session_id, &cfg.workspace, &cfg.dir);
        c.ensure()?;
        Some(c)
    } else {
        None
    };
    let browser = match (&container, cfg.browser) {
        (Some(c), true) => Some(BrowserManager::new(c.clone(), &cfg.dir, DEFAULT_POOL_KEY)?),
        _ => None,
    };

    // 接管（文档 03）：解密状态文件并导入到 Chromium，登录状态不用重登。
    if let (Some(bm), Some((_seq, b))) = (&browser, &plan.last_browser) {
        bm.restore(b)?;
    } else if let (Some(bm), Some(seed)) = (&browser, &cfg.browser_seed) {
        let raw: Value = serde_json::from_slice(&std::fs::read(seed)?)?;
        bm.import(&raw)?;
    }

    let agent_runtime = Arc::new(AgentRuntime::new(&cfg.workspace, None));
    // 未配置 coordinator 时保持单机行为：本地租约永远允许外部操作。
    // 配置后由调用方传入背景续约的真实租约；闸门只读同一份本地状态，不联网。
    let driver_lease = delivered_lease
        .unwrap_or_else(|| DriverLease::local(&cfg.session_id, log_epoch));
    let external_lease = LeaseGuard::from_driver(&driver_lease, false);
    let replica = driver_lease.replica();
    let turn_metrics = Arc::new(TurnMetrics::default());
    let runtime = Arc::new(HarnessRuntime {
        log: Mutex::new(log),
        cache: Mutex::new(MessageCache::default()),
        log_path: path,
        workspace: cfg.workspace.clone(),
        checkpointer,
        container,
        browser,
        agent: agent_runtime.clone(),
        external_lease,
        replica,
        metrics: turn_metrics.clone(),
    });

    // GDK 的 messages_since_kickoff 需要一个用户消息作为回合起点。
    // `--provider` 时可用 JITA_PROVIDER_PROMPT 或客户端「凭据」页配置真实任务，
    // 避免小模型被默认 kickoff 文本带偏（默认保持脚本模式不变）。
    if !rp
        .records
        .iter()
        .any(|r| r.kind == RecordKind::UserMessage)
    {
        let kickoff = Message::user().with_text(crate::provider::kickoff_prompt());
        let mut log = runtime.log.lock().unwrap();
        let metrics = runtime.metrics.snapshot(log.records());
        log.append(
            RecordKind::UserMessage,
            serde_json::to_value(&kickoff)?,
            |r| {
                r.metrics = Some(metrics);
            },
        )?;
    }

    let tool_op: Arc<dyn Operation<HarnessSession, ConversationEffect>> = Arc::new(
        ToolOperation::<HarnessSession>::new().with_provider(
            Arc::new(HarnessToolProvider {
                runtime: runtime.clone(),
            }) as Arc<dyn ToolProvider<HarnessSession>>,
        ),
    );
    // 默认脚本推理（确定性、无需凭据）；`--provider` 时换成
    // goose-providers 的真实模型调用，模型返回的 tool_calls 由同一个
    // ToolOperation 执行，会话日志格式不变。
    // 文档 15 阶段 F：agent frontmatter 的 model/variant/temperature/top_p/
    // steps/request_headers/request_body 覆盖 provider 配置与推理步数。
    let ov = agent_runtime.model_overrides();
    let eff_steps = ov.steps.unwrap_or(cfg.steps);
    let infer: Arc<dyn Inference<HarnessSession, ConversationEffect>> = if cfg.provider {
        let mut pcfg = crate::provider::ProviderConfig::from_env()?
            .context("--provider 需要配置模型提供方（JITA_PROVIDER_BASE_URL 或客户端「凭据」页）")?;
        // 文档 15：没有显式 system prompt 时，用 agent 组装的完整提示词
        // （身份/环境/instructions/agent 提示/工具清单/副作用约束）。
        if !pcfg.system_explicit {
            pcfg.system_prompt = agent_runtime.system_prompt(&cfg.workspace);
        }
        if let Some(ref m) = ov.model {
            pcfg.model = m.clone();
        }
        pcfg.temperature = ov.temperature;
        pcfg.top_p = ov.top_p;
        pcfg.request_headers = ov.headers.clone();
        for (k, v) in crate::provider::session_headers(&pcfg.base_url, &cfg.session_id) {
            pcfg.request_headers.entry(k).or_insert(v);
        }
        pcfg.request_body = ov.body.clone();
        // 文档 15 阶段 I：把域化 hooks（model 域）与运行时自动压缩
        // 一起接进真实模型推理（只在请求边界折叠，不动会话日志）。
        let mut pi = crate::provider::ProviderInference::with_hooks(
            &pcfg,
            eff_steps,
            Some(agent_runtime.hooks.clone()),
        )?;
        pi.compaction = agent_runtime.compaction.clone();
        pi.metrics = runtime.metrics.clone();
        let fallback_runtime = runtime.clone();
        pi.fallback_log = Some(Arc::new(move |payload| {
            let mut log = fallback_runtime.log.lock().unwrap();
            let metrics = fallback_runtime.metrics.snapshot(log.records());
            log.append(RecordKind::ClientInstruction, payload, |r| {
                r.metrics = Some(metrics);
            })?;
            Ok(())
        }));
        Arc::new(pi)
    } else {
        Arc::new(ScriptedInference {
            steps: eff_steps,
            step_delay_ms: cfg.step_delay_ms,
        })
    };
    let steps = vec![Step::Operation(tool_op), Step::Inference(infer)];

    // 文档 15 阶段 I：域化 hooks（session 域，会话创建）
    agent_runtime.fire_hook(&HookEvent::SessionCreated {
        session_id: cfg.session_id.clone(),
    });
    let machine = StateMachine::new(steps, cancel.clone());
    let (tx, _rx) = mpsc::unbounded_channel();
    let emitter = Emitter::new(tx, cancel.clone());
    machine
        .run(runtime.as_ref(), &cfg.session_id, &emitter)
        .await?;

    // 文档 15 阶段 O：会话循环结束 → SessionIdle（对齐 opencode session.idle）。
    // 默认只记录到 HookBus.event_log（不写日志，M0–M5 的 final_seq 不变）；
    // JITA_AGENT_HOOKS=1 时把反馈作为 ClientInstruction 落盘，GUI/tui 可见。
    let idle_fb = agent_runtime.fire_hook(&HookEvent::SessionIdle {
        session_id: cfg.session_id.clone(),
    });
    if agent_runtime.hooks_to_log && !idle_fb.is_empty() {
        let mut log = runtime.log.lock().unwrap();
        log.append(
            RecordKind::ClientInstruction,
            json!({ "hook": { "tool": "session.idle", "feedback": idle_fb } }),
            |_| {},
        )?;
    }
    // 文档 12 S5：停止是「当前这一步结束后停」。状态机收到取消后不再开始
    // 新步骤；这里写一条可见的回合结束记录，方便 replay / GUI 区分正常结束与
    // 信号停止，后续继续发消息时可从同一份日志接着跑。
    if cancel.is_cancelled() {
        let mut log = runtime.log.lock().unwrap();
        log.append(
            RecordKind::ClientInstruction,
            json!({ "turn_stopped": { "reason": "cancelled" } }),
            |_| {},
        )?;
    }

    let rp = session_log::replay(&runtime.log_path)?;
    let metrics = runtime.metrics.snapshot(&rp.records);
    Ok(GdkReport {
        recovered_records,
        final_seq: rp.next_seq,
        messages: rp
            .records
            .iter()
            .filter(|r| matches!(r.kind, RecordKind::UserMessage | RecordKind::AssistantMessage))
            .count(),
        tool_calls: rp
            .records
            .iter()
            .filter(|r| r.kind == RecordKind::ToolResult)
            .count(),
        metrics,
        hook_events: agent_runtime.hooks.event_log(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jita_core::side_effect::LeaseView;

    #[test]
    fn conversation_replay_is_stateless() {
        // load() 只从日志重建，不在内存里累积状态。
        let c = Conversation::new_unvalidated([
            Message::user().with_text("go"),
            Message::assistant().with_tool_request(
                "call-0",
                Ok(CallToolRequestParams::new("write_file")),
            ),
        ]);
        assert_eq!(tool_request_count(&c), 1);
    }

    /// 文档 00/02/13：租约降级时 gdk 的外部副作用分支必须暂停在写意图之前；
    /// 内部工具照常执行，租约恢复后同一调用只产生一次远端副作用。
    #[tokio::test]
    async fn m3_external_push_paused_by_lease_then_resumes_once() {
        let root = std::env::temp_dir().join(format!(
            "jita-gdk-lease-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sessions = root.join("sessions");
        let workspace = root.join("ws");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();

        let path = log_path(&sessions, "s1");
        let (log, _) = SessionLog::open(&path, "s1", 3).unwrap();
        let lease = Arc::new(Mutex::new(LeaseView {
            epoch: 3,
            is_driver: true,
            replica_acked: true,
            external_allowed: false,
            note: "coordinator 不可达 · 不能替补，外部操作暂停".into(),
        }));
        let runtime = Arc::new(HarnessRuntime {
            log: Mutex::new(log),
            cache: Mutex::new(MessageCache::default()),
            log_path: path.clone(),
            workspace: workspace.clone(),
            checkpointer: None,
            container: None,
            browser: None,
            agent: Arc::new(AgentRuntime::new(&workspace, Some("build"))),
            external_lease: LeaseGuard::from_shared(lease.clone(), false),
            replica: None,
            metrics: Arc::new(TurnMetrics::default()),
        });
        let provider = HarnessToolProvider { runtime: runtime.clone() };
        let session = HarnessSession {
            id: "s1".into(),
            conversation: Conversation::new_unvalidated(Vec::<Message>::new()),
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let emitter = Emitter::new(tx, CancellationToken::new());

        let push_args = json!({
            "command": "git push origin main",
            "idempotency_key": "push:gdk:main",
        });
        let push_request = || {
            CallToolRequestParams::new("external_push")
                .with_arguments(push_args.as_object().unwrap().clone())
        };

        // 暂停：不执行远端操作，也不留下可被恢复流程重做的外部意图。
        let paused = provider
            .call(&session, "call-push", push_request(), &emitter)
            .await
            .unwrap_err();
        assert!(
            format!("{paused:?}").contains("external_paused"),
            "应是结构化 external_paused：{paused:?}"
        );
        let remote = sessions.join("remote.log");
        assert!(!remote.exists(), "暂停时不得产生远端副作用");
        {
            let log = runtime.log.lock().unwrap();
            assert!(
                !log.records().iter().any(|r| {
                    matches!(r.kind, RecordKind::ToolIntent | RecordKind::ToolResult)
                        && r.intent_key.as_deref() == Some("call-push")
                }),
                "暂停发生在写意图之前，重启恢复不得重做"
            );
        }

        // 内部工作照常：写文件不需要租约。
        let write_args = json!({"path": "internal.txt", "content": "内部写文件继续\n"});
        provider
            .call(
                &session,
                "call-write",
                CallToolRequestParams::new("write_file")
                    .with_arguments(write_args.as_object().unwrap().clone()),
                &emitter,
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(workspace.join("internal.txt")).unwrap(),
            "内部写文件继续\n"
        );

        // 恢复可达：同一调用此时执行一次；再次调用只回放完成结果。
        lease.lock().unwrap().external_allowed = true;
        provider
            .call(&session, "call-push", push_request(), &emitter)
            .await
            .unwrap();
        provider
            .call(&session, "call-push", push_request(), &emitter)
            .await
            .unwrap();
        let text = std::fs::read_to_string(&remote).unwrap();
        assert_eq!(
            text.lines().filter(|l| l.contains("push:gdk:main")).count(),
            1,
            "同一幂等键只能执行一次：{text}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
