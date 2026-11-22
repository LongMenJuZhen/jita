//! 真实模型调用（文档 01「模型客户端用 goose-providers」）。
//!
//! 默认仍用 `ScriptedInference`（确定性、无 API key，便于跑故障注入验收）；
//! 配置 `JITA_PROVIDER_*` 后，`gdk-run --provider` 会把推理 step 换成
//! `ProviderInference` —— 经 `goose-providers` 的 OpenAI-compatible Provider
//! 真正发起 HTTP 请求，模型返回的 tool_calls 由 GDK 的 ToolOperation 执行。
//!
//! 生产端点（base_url / api_key / model）由用户提供；本地验收用
//! `tests/provider.rs` 里的 OpenAI-compatible mock 端点验证完整链路。

use anyhow::{Context, Result};
use async_trait::async_trait;
use goose_agent::operation::{
    ConversationEffect, Emitter, Inference, InferenceInput, Operation, OperationResult, applied,
};
use goose_provider_types::{
    base::Provider,
    conversation::{Conversation, message::Message},
    errors::ProviderError,
    model::ModelConfig,
};
use jita_agent::hooks::{HookBus, HookEvent};
use jita_agent::session::{CompactionSettings, compact_view};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::net::{SocketAddr, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

pub struct ProviderConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub system_prompt: String,
    /// 用户是否显式配置了 system prompt（环境变量或配置文件）。
    /// 为 false 时 `run_gdk` 会用 agent 组装的完整 system prompt 覆盖默认值。
    pub system_explicit: bool,
    /// 文档 15 阶段 F：agent frontmatter 的模型参数（model_overrides 覆盖）。
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub request_headers: BTreeMap<String, String>,
    pub request_body: BTreeMap<String, Value>,
    /// 主端点不可用时的降级端点；`None` 表示没有可用的本地兜底。
    pub fallback_base_url: Option<String>,
    pub fallback_api_key: String,
    pub fallback_model: String,
    /// 起标题 / 摘要 / 压缩优先使用的小模型（同一主端点）。
    pub small_model: Option<String>,
}

const DEFAULT_MODEL: &str = "gpt-4o-mini";
const DEFAULT_SYSTEM: &str = "你是 Jita 的脚本生成器。用 write_file 工具把结果写入工作区。";
const DEFAULT_FALLBACK_BASE_URL: &str = "http://127.0.0.1:11434";
const DEFAULT_FALLBACK_MODEL: &str = "qwen3.5:0.8b";

impl ProviderConfig {
    /// 配置来源优先级（文档 06 / 09）：
    /// `JITA_PROVIDER_*` 环境变量 > 客户端「凭据」页保存的本机 provider.toml
    /// > None（脚本推理）。
    pub fn from_env() -> Result<Option<Self>> {
        if let Ok(v) = std::env::var("JITA_PROVIDER_BASE_URL") {
            if !v.trim().is_empty() {
                return Ok(Some(Self {
                    base_url: v.trim().trim_end_matches('/').to_owned(),
                    api_key: std::env::var("JITA_PROVIDER_API_KEY").unwrap_or_default(),
                    model: env_or("JITA_PROVIDER_MODEL", DEFAULT_MODEL),
                    system_prompt: env_or("JITA_PROVIDER_SYSTEM", DEFAULT_SYSTEM),
                    system_explicit: std::env::var("JITA_PROVIDER_SYSTEM").is_ok(),
                    temperature: None,
                    top_p: None,
                    request_headers: BTreeMap::new(),
                    request_body: BTreeMap::new(),
                    fallback_base_url: env_optional("JITA_PROVIDER_FALLBACK_BASE_URL")
                        .or_else(default_local_fallback),
                    fallback_api_key: std::env::var("JITA_PROVIDER_FALLBACK_API_KEY")
                        .unwrap_or_default(),
                    fallback_model: env_optional("JITA_PROVIDER_FALLBACK_MODEL")
                        .or_else(|| env_optional("JITA_PROVIDER_SMALL_MODEL"))
                        .unwrap_or_else(|| DEFAULT_FALLBACK_MODEL.to_owned()),
                    small_model: env_optional("JITA_PROVIDER_SMALL_MODEL"),
                }));
            }
        }
        Self::from_saved(&jita_protocol::provider_config_path())
    }

    /// 从客户端保存的本机配置读。可传入临时路径做验收测试，不碰全局环境变量。
    /// 文件 IO 与解析在 `jita_core::config`（与客户端「凭据」页同一份代码）。
    pub fn from_saved(path: &std::path::Path) -> Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let s = jita_core::config::load(path)?;
        if !s.enabled || s.base_url.trim().is_empty() {
            return Ok(None);
        }
        let fallback_base_url = fallback_from_settings(&s);
        Ok(Some(Self {
            base_url: s.base_url.trim().trim_end_matches('/').to_owned(),
            api_key: s.api_key,
            model: non_empty_or(s.model.clone(), DEFAULT_MODEL),
            system_explicit: !s.system_prompt.trim().is_empty(),
            system_prompt: non_empty_or(s.system_prompt, DEFAULT_SYSTEM),
            temperature: None,
            top_p: None,
            request_headers: BTreeMap::new(),
            request_body: BTreeMap::new(),
            fallback_base_url,
            fallback_api_key: s.fallback_api_key,
            fallback_model: non_empty_or(
                if s.fallback_model.trim().is_empty() {
                    s.small_model.clone()
                } else {
                    s.fallback_model.clone()
                },
                DEFAULT_FALLBACK_MODEL,
            ),
            small_model: (!s.small_model.trim().is_empty()).then_some(s.small_model.clone()),
        }))
    }
}

fn env_optional(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn default_local_fallback() -> Option<String> {
    let addr: SocketAddr = "127.0.0.1:11434".parse().ok()?;
    TcpStream::connect_timeout(&addr, Duration::from_millis(80))
        .ok()
        .map(|_| DEFAULT_FALLBACK_BASE_URL.to_owned())
}

fn fallback_from_settings(s: &jita_protocol::ProviderSettings) -> Option<String> {
    let configured = s.fallback_base_url.trim();
    if !configured.is_empty() {
        return Some(configured.trim_end_matches('/').to_owned());
    }
    // 用户没有显式配置时不凭空连外部端点；只有本机 Ollama 真的可达才启用。
    default_local_fallback()
}

fn env_or(key: &str, default: &str) -> String {
    match std::env::var(key) {
        Ok(v) if !v.is_empty() => v,
        _ => default.to_owned(),
    }
}

fn non_empty_or(v: String, default: &str) -> String {
    if v.trim().is_empty() {
        default.to_owned()
    } else {
        v
    }
}

impl ProviderConfig {
    /// 杂活优先使用的模型名；未配置时保持原来的主模型行为。
    pub fn small_model_name(&self) -> Option<&str> {
        self.small_model.as_deref()
    }
}

/// GDK 回合起点的用户消息：`JITA_PROVIDER_PROMPT` 环境变量 > 本机配置 >
/// 默认脚本 kickoff（文档 06）。
pub fn kickoff_prompt() -> String {
    if let Ok(v) = std::env::var("JITA_PROVIDER_PROMPT") {
        if !v.trim().is_empty() {
            return v;
        }
    }
    let path = jita_protocol::provider_config_path();
    if path.exists() {
        if let Ok(s) = jita_core::config::load(&path) {
            if s.enabled && !s.kickoff_prompt.trim().is_empty() {
                return s.kickoff_prompt;
            }
        }
    }
    "run scripted M0 loop".to_owned()
}

/// 构造 goose-providers 的 OpenAI-compatible Provider。
/// `supports_streaming(false)` 让它走普通 JSON 响应（非 SSE），
/// 便于本地 mock 端点与不强制流式的兼容厂商。
/// OpenCode Go 要求每个会话带稳定的 `x-opencode-session`，否则拒绝路由
/// （真实调用实测：`MissingSessionID`）。按 jita 会话 id 生成，同一会话各回合不变，
/// 便于网关侧做缓存。
pub fn session_headers(base_url: &str, session_id: &str) -> Vec<(String, String)> {
    if base_url.contains("opencode.ai") {
        vec![("x-opencode-session".into(), format!("ses_jita_{session_id}"))]
    } else {
        Vec::new()
    }
}

pub fn build_provider(
    cfg: &ProviderConfig,
    requests: Arc<AtomicU64>,
) -> Result<Arc<dyn Provider>> {
    use goose_providers::api_client::{ApiClient, AuthMethod};
    use goose_providers::openai::OpenAiProviderBuilder;

    // reqwest 0.13 使用 rustls-no-provider，需要应用侧安装一个 crypto provider。
    let _ = rustls::crypto::ring::default_provider().install_default();

    let auth = if cfg.api_key.is_empty() {
        AuthMethod::NoAuth
    } else {
        AuthMethod::BearerToken(cfg.api_key.clone())
    };
    // base_url 是纯 origin（如 https://api.openai.com 或 http://127.0.0.1:PORT），
    // 请求路径由 builder 默认的 v1/chat/completions 拼接。
    let mut client = ApiClient::new_with_tls(cfg.base_url.clone(), auth, None)
        .context("构造 ApiClient")?;
    if cfg.base_url.starts_with("http://") {
        // 本地 mock 端点走明文 loopback；生产 https 保持默认策略。
        client = client.with_loopback_http_only()?;
    }
    // 每次真正发 HTTP 请求时累加（含 goose 内部重试），指标因此能和
    // mock 端点实际收到的请求数一一对齐。
    // 自定义请求头（agent 配置的 headers、OpenCode 的会话头等）在这里逐个加上，
    // 不依赖上游 provider 是否读取 ModelConfig.request_headers。
    let extra_headers: Vec<(String, String)> = cfg
        .request_headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    client = client.with_request_builder(Arc::new(move |request| {
        requests.fetch_add(1, Ordering::Relaxed);
        // 用自己的 user agent 标识身份（OpenCode 等网关要求，不要冒充通用 SDK）
        let mut request = request.header(
            "user-agent",
            concat!("jita/", env!("CARGO_PKG_VERSION")),
        );
        for (k, v) in &extra_headers {
            request = request.header(k.as_str(), v.as_str());
        }
        Ok(request)
    }));
    let provider = OpenAiProviderBuilder::new(client)
        .supports_streaming(false)
        .build();
    Ok(Arc::new(provider))
}

/// 用真实 Provider 驱动的推理 step（替换 ScriptedInference）。
pub struct ProviderInference {
    pub provider: Arc<dyn Provider>,
    pub fallback_provider: Option<Arc<dyn Provider>>,
    pub base_url: String,
    pub fallback_base_url: Option<String>,
    pub model: ModelConfig,
    pub fallback_model: Option<ModelConfig>,
    pub system_prompt: String,
    /// 最多推理多少次（防小模型不调用工具时空转死循环）。
    pub steps: usize,
    /// 文档 15 阶段 I：域化 hooks（model/aisdk 域，ModelRequest / ModelResponse）
    pub hooks: Option<Arc<HookBus>>,
    /// 文档 15 阶段 I：在发给模型的请求边界做自动压缩（opt-in，默认关闭）。
    /// 只影响本次请求的 messages，不动会话日志/状态机（日志仍是唯一真相）。
    pub compaction: CompactionSettings,
    /// 本回合共享的指标；`run_gdk` 注入后 GdkReport 能拿到真实请求耗时。
    pub metrics: Arc<crate::gdk::TurnMetrics>,
    /// 主 / 降级端点实际发出的 HTTP 请求数（含内部重试）。
    primary_requests: Arc<AtomicU64>,
    fallback_requests: Arc<AtomicU64>,
    /// 降级结构化日志回调。参数只含原因与端点，不含 API key。
    pub fallback_log: Option<Arc<FallbackLogger>>,
    calls: AtomicUsize,
    fallback_active: AtomicBool,
}

pub type FallbackLogger = dyn Fn(Value) -> Result<()> + Send + Sync;

/// 文档 15 阶段 I：把「发给模型的 messages」在请求边界折叠成
/// 一条压缩摘要 + 尾部 `keep` 条原文。日志与状态机语义完全不变，
/// 所以脚本模式（ScriptedInference 依赖 conversation 计数推进）零回归。
/// 抽成纯函数便于单测（不需要真的连 provider）。
pub fn compact_request_messages(
    messages: &[Message],
    s: &CompactionSettings,
) -> Option<Vec<Message>> {
    if !s.auto {
        return None;
    }
    let texts: Vec<String> = messages
        .iter()
        .map(|m| serde_json::to_string(m).unwrap_or_default())
        .collect();
    let view = compact_view(&texts, s)?;
    let summary = view[0].clone();
    let keep = s.keep.min(messages.len());
    let mut out = vec![Message::user().with_text(summary)];
    out.extend(messages[messages.len() - keep..].iter().cloned());
    Some(out)
}

/// 文档 15 阶段 F：把 ProviderConfig 里 agent 级模型参数装进 `ModelConfig`。
/// 抽成纯函数便于单测（不需要真的连 provider）。
pub fn model_config(cfg: &ProviderConfig) -> ModelConfig {
    let mut model = ModelConfig::new(cfg.model.clone());
    model.temperature = cfg.temperature;
    let mut params: HashMap<String, Value> = HashMap::new();
    if let Some(top_p) = cfg.top_p {
        params.insert("top_p".into(), json!(top_p));
    }
    for (k, v) in &cfg.request_body {
        params.insert(k.clone(), v.clone());
    }
    if !params.is_empty() {
        model.request_params = Some(params);
    }
    if !cfg.request_headers.is_empty() {
        model.request_headers = Some(
            cfg.request_headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
    }
    model
}

/// 哪些主端点错误值得切到本地兜底：断连 / 超时 / 5xx / 429 / 402。
/// 参数错误、鉴权失败等不降级，避免把配置问题伪装成可用。
fn fallback_reason(error: &ProviderError) -> Option<(&'static str, String)> {
    match error {
        ProviderError::NetworkError(detail) => {
            let lower = detail.to_ascii_lowercase();
            let reason = if lower.contains("timed out") || lower.contains("timeout") {
                "timeout"
            } else {
                "network"
            };
            Some((reason, detail.clone()))
        }
        ProviderError::ServerError(detail) => Some(("server_error", detail.clone())),
        ProviderError::RateLimitExceeded { details, .. } => Some(("rate_limit", details.clone())),
        ProviderError::CreditsExhausted { details, .. } => {
            Some(("credits_exhausted", details.clone()))
        }
        _ => None,
    }
}

impl ProviderInference {
    pub fn new(cfg: &ProviderConfig, steps: usize) -> Result<Self> {
        Self::with_hooks(cfg, steps, None)
    }

    /// 文档 15 阶段 I：带域化 hooks 的构造（model 域事件）。
    pub fn with_hooks(
        cfg: &ProviderConfig,
        steps: usize,
        hooks: Option<Arc<HookBus>>,
    ) -> Result<Self> {
        let primary_requests = Arc::new(AtomicU64::new(0));
        let fallback_requests = Arc::new(AtomicU64::new(0));
        let fallback_provider = match &cfg.fallback_base_url {
            Some(base_url) => {
                let fallback = ProviderConfig {
                    base_url: base_url.clone(),
                    api_key: cfg.fallback_api_key.clone(),
                    model: cfg.fallback_model.clone(),
                    system_prompt: cfg.system_prompt.clone(),
                    system_explicit: cfg.system_explicit,
                    temperature: cfg.temperature,
                    top_p: cfg.top_p,
                    request_headers: cfg.request_headers.clone(),
                    request_body: cfg.request_body.clone(),
                    fallback_base_url: None,
                    fallback_api_key: String::new(),
                    fallback_model: cfg.fallback_model.clone(),
                    small_model: cfg.small_model.clone(),
                };
                build_provider(&fallback, fallback_requests.clone()).ok()
            }
            None => None,
        };
        let fallback_model = fallback_provider
            .as_ref()
            .map(|_| ModelConfig::new(cfg.fallback_model.clone()));
        Ok(Self {
            provider: build_provider(cfg, primary_requests.clone())?,
            fallback_provider,
            base_url: cfg.base_url.clone(),
            fallback_base_url: cfg.fallback_base_url.clone(),
            model: model_config(cfg),
            fallback_model,
            system_prompt: cfg.system_prompt.clone(),
            steps,
            hooks,
            compaction: CompactionSettings::default(),
            metrics: Arc::new(crate::gdk::TurnMetrics::default()),
            primary_requests,
            fallback_requests,
            fallback_log: None,
            calls: AtomicUsize::new(0),
            fallback_active: AtomicBool::new(false),
        })
    }

    fn provider_endpoint(&self) -> &str {
        &self.base_url
    }

    fn fallback_endpoint(&self) -> &str {
        self.fallback_base_url.as_deref().unwrap_or("")
    }

    /// 把两个端点真实发出的 HTTP 请求数同步进本回合指标。
    fn sync_model_round_trips(&self) {
        let total = self.primary_requests.load(Ordering::Relaxed)
            + self.fallback_requests.load(Ordering::Relaxed);
        self.metrics.set_model_round_trips(total);
    }
}

#[async_trait]
impl Operation<crate::gdk::HarnessSession, ConversationEffect> for ProviderInference {
    fn name(&self) -> &'static str {
        "llm_provider"
    }
}

#[async_trait]
impl Inference<crate::gdk::HarnessSession, ConversationEffect> for ProviderInference {
    fn applies(&self, _conversation: &Conversation) -> bool {
        self.calls.load(Ordering::SeqCst) < self.steps
    }

    async fn infer(
        &self,
        _session: &crate::gdk::HarnessSession,
        conversation: &Conversation,
        input: InferenceInput,
        _emit: &Emitter,
    ) -> Result<OperationResult<ConversationEffect>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        // 文档 15 阶段 I：域化 hooks（model/aisdk 域）。DefaultHook 对这两个
        // 事件不产生反馈，因此默认不改变会话日志；自定义 hook 可在 event_log 观察。
        let using_fallback = self.fallback_active.load(Ordering::SeqCst);
        let messages: Vec<Message> = conversation
            .messages()
            .iter()
            .filter(|m| m.is_agent_visible())
            .cloned()
            .collect();
        // 文档 15 阶段 I：运行时自动压缩。只在「发给模型的请求」边界折叠，
        // 不动会话日志 / 状态机语义（日志仍是唯一真相）。applies() 用独立的
        // calls 计数推进，所以折叠 requests 不会让状态机死循环；脚本模式
        // 走 ScriptedInference，完全不经过这里，零回归。
        let (request_messages, compacted_chars) =
            match compact_request_messages(&messages, &self.compaction) {
                Some(folded) => {
                    let chars: usize = folded
                        .iter()
                        .map(|m| serde_json::to_string(m).map(|s| s.len()).unwrap_or(0))
                        .sum();
                    (folded, Some(chars))
                }
                None => (messages.clone(), None),
            };
        if let (Some(hooks), Some(chars)) = (&self.hooks, compacted_chars) {
            hooks.fire(&HookEvent::Compacted { chars });
        }
        let (active_provider, active_model) = if using_fallback {
            (
                self.fallback_provider
                    .as_ref()
                    .context("降级端点未初始化")?,
                self.fallback_model.as_ref().context("降级模型未初始化")?,
            )
        } else {
            (&self.provider, &self.model)
        };
        if let Some(hooks) = &self.hooks {
            hooks.fire(&HookEvent::ModelRequest {
                model: active_model.model_name.clone(),
            });
        }
        let started = Instant::now();
        let result = active_provider
            .complete(
                active_model,
                &self.system_prompt,
                &request_messages,
                &input.tools,
            )
            .await;
        self.metrics.record_model_duration(started.elapsed());
        self.sync_model_round_trips();
        let (message, _usage, response_model) = match result {
            Ok(ok) => (ok.0, ok.1, active_model.model_name.clone()),
            Err(error) if !using_fallback => {
                let Some((fallback_provider, fallback_model)) = self
                    .fallback_provider
                    .as_ref()
                    .zip(self.fallback_model.as_ref())
                else {
                    return Err(anyhow::anyhow!("LLM provider 调用失败: {error}"));
                };
                let Some((reason, detail)) = fallback_reason(&error) else {
                    return Err(anyhow::anyhow!("LLM provider 调用失败: {error}"));
                };
                self.fallback_active.store(true, Ordering::SeqCst);
                let payload = json!({
                    "provider_fallback": {
                        "reason": reason,
                        "detail": detail,
                        "from": self.model.model_name,
                        "to": fallback_model.model_name,
                        "from_base_url": self.provider_endpoint(),
                        "to_base_url": self.fallback_endpoint(),
                    }
                });
                if let Some(log) = &self.fallback_log {
                    log(payload).context("写降级记录")?;
                }
                if let Some(hooks) = &self.hooks {
                    hooks.fire(&HookEvent::ModelRequest {
                        model: fallback_model.model_name.clone(),
                    });
                }
                let started = Instant::now();
                let fallback = fallback_provider
                    .complete(
                        fallback_model,
                        &self.system_prompt,
                        &request_messages,
                        &input.tools,
                    )
                    .await;
                self.metrics.record_model_duration(started.elapsed());
                self.sync_model_round_trips();
                match fallback {
                    Ok(ok) => (ok.0, ok.1, fallback_model.model_name.clone()),
                    Err(fallback_error) => {
                        return Err(anyhow::anyhow!(
                            "主模型不可用且降级模型失败：主={error}；降级={fallback_error}"
                        ));
                    }
                }
            }
            Err(error) => return Err(anyhow::anyhow!("LLM provider 调用失败: {error}")),
        };
        if let Some(hooks) = &self.hooks {
            let chars = serde_json::to_string(&message).map(|s| s.len()).unwrap_or(0);
            hooks.fire(&HookEvent::ModelResponse {
                model: response_model,
                chars,
            });
        }
        // 模型返回的 assistant message（含 tool request）交给 EffectHandler
        // 落进会话日志，再由 ToolOperation 执行工具。
        applied(vec![ConversationEffect::AppendMessage(message)])
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn opencode_gets_stable_session_header_others_do_not() {
        let h = session_headers("https://opencode.ai/inference/go/openai", "s1");
        assert_eq!(h, vec![("x-opencode-session".to_owned(), "ses_jita_s1".to_owned())]);
        // 同一会话各回合不变
        assert_eq!(h, session_headers("https://opencode.ai/inference/go/openai", "s1"));
        assert!(session_headers("http://127.0.0.1:11434", "s1").is_empty());
    }

    use super::*;

    #[test]
    fn model_config_carries_agent_overrides() {
        let mut body = BTreeMap::new();
        body.insert("variant".into(), json!("thinking"));
        body.insert("custom".into(), json!(42));
        let mut headers = BTreeMap::new();
        headers.insert("X-Jita-Agent".into(), "custom".into());
        let cfg = ProviderConfig {
            base_url: "http://127.0.0.1:1".into(),
            api_key: String::new(),
            model: "qwen3.5:0.8b".into(),
            system_prompt: "sys".into(),
            system_explicit: false,
            temperature: Some(0.3),
            top_p: Some(0.9),
            request_headers: headers,
            request_body: body,
            fallback_base_url: None,
            fallback_api_key: String::new(),
            fallback_model: DEFAULT_FALLBACK_MODEL.into(),
            small_model: None,
        };
        let m = model_config(&cfg);
        assert_eq!(m.model_name, "qwen3.5:0.8b");
        assert_eq!(m.temperature, Some(0.3));
        let params = m.request_params.unwrap();
        // f32 0.9 经 JSON 序列化是 0.8999999761581421（f32→f64 表示），用近似比较
        assert!((params["top_p"].as_f64().unwrap() - 0.9).abs() < 1e-6);
        assert_eq!(params.get("variant"), Some(&json!("thinking")));
        assert_eq!(params.get("custom"), Some(&json!(42)));
        assert_eq!(
            m.request_headers
                .unwrap()
                .get("X-Jita-Agent")
                .map(String::as_str),
            Some("custom")
        );
    }

    #[test]
    fn compact_request_messages_folds_only_when_enabled() {
        let msgs: Vec<Message> = (0..12)
            .map(|i| Message::user().with_text(format!("message {i} {}", "x".repeat(50))))
            .collect();
        let mut s = CompactionSettings::default();
        s.auto = true;
        s.max_chars = 100; // 远小于总长，必触发
        s.keep = 2;
        let folded = compact_request_messages(&msgs, &s).unwrap();
        assert_eq!(folded.len(), 3, "1 条摘要 + 尾部 keep=2 条原文");
        // 确定性：同一输入幂等
        assert_eq!(
            folded.len(),
            compact_request_messages(&msgs, &s).unwrap().len()
        );
        // 关闭时不折叠
        s.auto = false;
        assert!(compact_request_messages(&msgs, &s).is_none());
        // 阈值内不折叠
        s.auto = true;
        s.max_chars = 10_000_000;
        assert!(compact_request_messages(&msgs, &s).is_none());
    }

    #[test]
    fn domain_hooks_register_and_has() {
        let bus = HookBus::new();
        assert!(!bus.has(jita_agent::hooks::HookDomain::Model));
        assert!(jita_agent::hooks::HookDomain::all().len() == 8);
    }
}
