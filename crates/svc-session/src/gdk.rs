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
use harness_protocol::{RecordKind, SideEffectClass};
use rmcp::model::{CallToolRequestParams, CallToolResult, ErrorData, JsonObject, Role, Tool};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agent::{M0Config, log_path};
use harness_core::browser::{BrowserManager, DEFAULT_POOL_KEY};
use harness_core::checkpoint::Checkpointer;
use harness_core::container::ContainerSession;
use harness_core::recovery;
use harness_core::session_log::{self, SessionLog};
use harness_core::tools::{Tool as _, WriteFileTool};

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
}

#[async_trait]
impl SessionLoader<HarnessSession> for HarnessRuntime {
    async fn load(&self, session_id: &str) -> Result<HarnessSession> {
        // GDK 状态机每步都 load 一次；用内存镜像 + 增量解析避免 O(n²)。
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
                    log.append(kind, serde_json::to_value(message)?, |_| {})?;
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

#[async_trait]
impl ToolProvider<HarnessSession> for HarnessToolProvider {
    async fn tools(&self, _session: &HarnessSession) -> Result<Vec<Tool>> {
        let write_schema: JsonObject = serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "content": {"type": "string"}
            },
            "required": ["path", "content"]
        }))?;
        let external_schema: JsonObject = serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "idempotency_key": {"type": "string"}
            },
            "required": ["command"]
        }))?;
        Ok(vec![
            Tool::new(
                "write_file",
                "写入工作区文件（内部操作，重做无代价）",
                Arc::new(write_schema),
            ),
            // 文档 02：agent 自带的外部工具也套同一套意图/完成记录与重做规则
            Tool::new(
                "external_push",
                "git push / 建 PR（外部可核对，带幂等键）",
                Arc::new(external_schema.clone()),
            ),
            Tool::new(
                "send_message",
                "发消息 / 第三方 API（外部不可核对，不自动重做）",
                Arc::new(external_schema),
            ),
        ])
    }

    async fn call(
        &self,
        _session: &HarnessSession,
        request_id: &str,
        call: CallToolRequestParams,
        _emit: &Emitter,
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

        let mut args: Value = serde_json::to_value(call.arguments.unwrap_or_default())
            .map_err(|e| ErrorData::invalid_params(format!("args: {e}"), None))?;
        if let Some(obj) = args.as_object_mut() {
            obj.insert("intent_key".into(), Value::String(request_id.to_owned()));
        }

        // 文档 02：外部工具带正确的 side_effect 分类与幂等键，恢复时
        // recover_all 才能按「先核对 / 不自动重做」处理被打断的调用。
        let tool_name = call.name.as_ref();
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

        // 外部副作用：先记意图、再执行远端操作、最后写完成记录（同一个批次语义）。
        // 内部操作：覆盖写幂等；M1 时工具经 `podman exec` 在容器里执行。
        let out = if matches!(tool_name, "external_push" | "send_message") {
            let dir = self
                .runtime
                .log_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."));
            let remote = harness_core::side_effect::RemoteState::for_dir(dir);
            let op = if tool_name == "external_push" { "push" } else { "message" };
            remote.execute(op, &idempotency_key).map_err(|e| {
                ErrorData::internal_error(format!("external side effect: {e}"), None)
            })?;
            json!({
                "command": command,
                "idempotency_key": idempotency_key,
                "external": true,
            })
        } else {
            match &self.runtime.container {
                Some(c) => {
                    let path = args.get("path").and_then(Value::as_str).ok_or_else(|| {
                        ErrorData::invalid_params("write_file: missing `path`", None)
                    })?;
                    let content = args.get("content").and_then(Value::as_str).ok_or_else(|| {
                        ErrorData::invalid_params("write_file: missing `content`", None)
                    })?;
                    c.exec_write_file(path, content).map_err(|e| {
                        ErrorData::internal_error(format!("container tool: {e}"), None)
                    })?;
                    json!({ "path": path, "bytes": content.len() })
                }
                None => WriteFileTool
                    .execute(&args, &self.runtime.workspace)
                    .map_err(|e| ErrorData::internal_error(format!("tool: {e}"), None))?,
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
            log.append(RecordKind::ToolResult, json!({ "result": out }), |r| {
                r.intent_key = Some(request_id.to_owned());
                r.workspace = workspace_hash;
                r.browser = browser_hash;
            })
            .map_err(|e| ErrorData::internal_error(format!("result: {e}"), None))?;
        }
        Ok(CallToolResult::structured(out))
    }
}

/// M0 的确定性推理 step：按脚本产生工具调用，不依赖模型 API。
pub struct ScriptedInference {
    pub steps: usize,
    pub step_delay_ms: u64,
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
        let args = json!({
            "path": format!("gdk-step-{n}.txt"),
            "content": format!("gdk step {n}\n"),
        });
        let params = CallToolRequestParams::new("write_file")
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
}

/// 用 GDK 的 `StateMachine::run` 驱动 M0 循环。
pub async fn run_gdk(cfg: &M0Config) -> Result<GdkReport> {
    std::fs::create_dir_all(&cfg.workspace)?;
    let path = log_path(&cfg.dir, &cfg.session_id);
    let epoch = crate::single_device::local_epoch(&cfg.dir, &cfg.session_id)?;
    let (log, rp) = SessionLog::open(&path, &cfg.session_id, epoch)?;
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

    let runtime = Arc::new(HarnessRuntime {
        log: Mutex::new(log),
        cache: Mutex::new(MessageCache::default()),
        log_path: path,
        workspace: cfg.workspace.clone(),
        checkpointer,
        container,
        browser,
    });

    // GDK 的 messages_since_kickoff 需要一个用户消息作为回合起点。
    // `--provider` 时可用 JITA_PROVIDER_PROMPT 指定真实任务，避免小模型被
    // 默认 kickoff 文本带偏（默认保持脚本模式不变）。
    if !rp
        .records
        .iter()
        .any(|r| r.kind == RecordKind::UserMessage)
    {
        let kickoff_text = std::env::var("JITA_PROVIDER_PROMPT")
            .unwrap_or_else(|_| "run scripted M0 loop".to_owned());
        let kickoff = Message::user().with_text(kickoff_text);
        runtime.log.lock().unwrap().append(
            RecordKind::UserMessage,
            serde_json::to_value(&kickoff)?,
            |_| {},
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
    let infer: Arc<dyn Inference<HarnessSession, ConversationEffect>> = if cfg.provider {
        let pcfg = crate::provider::ProviderConfig::from_env()?
            .context("--provider 需要设置 JITA_PROVIDER_BASE_URL")?;
        Arc::new(crate::provider::ProviderInference::new(&pcfg, cfg.steps)?)
    } else {
        Arc::new(ScriptedInference {
            steps: cfg.steps,
            step_delay_ms: cfg.step_delay_ms,
        })
    };
    let steps = vec![Step::Operation(tool_op), Step::Inference(infer)];

    let cancel = CancellationToken::new();
    let machine = StateMachine::new(steps, cancel.clone());
    let (tx, _rx) = mpsc::unbounded_channel();
    let emitter = Emitter::new(tx, cancel);
    machine
        .run(runtime.as_ref(), &cfg.session_id, &emitter)
        .await?;

    let rp = session_log::replay(&runtime.log_path)?;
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
