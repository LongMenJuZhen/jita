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
    model::ModelConfig,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

pub struct ProviderConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub system_prompt: String,
    /// 用户是否显式配置了 system prompt（环境变量或配置文件）。
    /// 为 false 时 `run_gdk` 会用 agent 组装的完整 system prompt 覆盖默认值。
    pub system_explicit: bool,
}

const DEFAULT_MODEL: &str = "gpt-4o-mini";
const DEFAULT_SYSTEM: &str = "你是 Jita 的脚本生成器。用 write_file 工具把结果写入工作区。";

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
        Ok(Some(Self {
            base_url: s.base_url.trim().trim_end_matches('/').to_owned(),
            api_key: s.api_key,
            model: non_empty_or(s.model, DEFAULT_MODEL),
            system_explicit: !s.system_prompt.trim().is_empty(),
            system_prompt: non_empty_or(s.system_prompt, DEFAULT_SYSTEM),
        }))
    }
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
pub fn build_provider(cfg: &ProviderConfig) -> Result<Arc<dyn Provider>> {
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
    let provider = OpenAiProviderBuilder::new(client)
        .supports_streaming(false)
        .build();
    Ok(Arc::new(provider))
}

/// 用真实 Provider 驱动的推理 step（替换 ScriptedInference）。
pub struct ProviderInference {
    pub provider: Arc<dyn Provider>,
    pub model: ModelConfig,
    pub system_prompt: String,
    /// 最多推理多少次（防小模型不调用工具时空转死循环）。
    pub steps: usize,
    calls: AtomicUsize,
}

impl ProviderInference {
    pub fn new(cfg: &ProviderConfig, steps: usize) -> Result<Self> {
        Ok(Self {
            provider: build_provider(cfg)?,
            model: ModelConfig::new(cfg.model.clone()),
            system_prompt: cfg.system_prompt.clone(),
            steps,
            calls: AtomicUsize::new(0),
        })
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
        let messages: Vec<Message> = conversation
            .messages()
            .iter()
            .filter(|m| m.is_agent_visible())
            .cloned()
            .collect();
        let (message, _usage) = self
            .provider
            .complete(
                &self.model,
                &self.system_prompt,
                &messages,
                &input.tools,
            )
            .await
            .map_err(|e| anyhow::anyhow!("LLM provider 调用失败: {e}"))?;
        // 模型返回的 assistant message（含 tool request）交给 EffectHandler
        // 落进会话日志，再由 ToolOperation 执行工具。
        applied(vec![ConversationEffect::AppendMessage(message)])
    }
}
