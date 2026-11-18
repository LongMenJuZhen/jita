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
use std::sync::Arc;

pub struct ProviderConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub system_prompt: String,
}

impl ProviderConfig {
    /// 从环境变量读配置；缺少 base_url 时返回 None（用脚本推理）。
    pub fn from_env() -> Result<Option<Self>> {
        let base_url = match std::env::var("JITA_PROVIDER_BASE_URL") {
            Ok(v) if !v.is_empty() => v,
            _ => return Ok(None),
        };
        Ok(Some(Self {
            base_url,
            api_key: std::env::var("JITA_PROVIDER_API_KEY").unwrap_or_default(),
            model: std::env::var("JITA_PROVIDER_MODEL")
                .unwrap_or_else(|_| "gpt-4o-mini".to_owned()),
            system_prompt: std::env::var("JITA_PROVIDER_SYSTEM").unwrap_or_else(|_| {
                "你是 Jita 的脚本生成器。用 write_file 工具把结果写入工作区。".to_owned()
            }),
        }))
    }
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
    pub steps: usize,
}

impl ProviderInference {
    pub fn new(cfg: &ProviderConfig, steps: usize) -> Result<Self> {
        Ok(Self {
            provider: build_provider(cfg)?,
            model: ModelConfig::new(cfg.model.clone()),
            system_prompt: cfg.system_prompt.clone(),
            steps,
        })
    }
}

fn tool_request_count(conversation: &Conversation) -> usize {
    conversation
        .messages()
        .iter()
        .flat_map(|m| &m.content)
        .filter(|c| c.as_tool_request().is_some())
        .count()
}

#[async_trait]
impl Operation<crate::gdk::HarnessSession, ConversationEffect> for ProviderInference {
    fn name(&self) -> &'static str {
        "llm_provider"
    }
}

#[async_trait]
impl Inference<crate::gdk::HarnessSession, ConversationEffect> for ProviderInference {
    fn applies(&self, conversation: &Conversation) -> bool {
        tool_request_count(conversation) < self.steps
    }

    async fn infer(
        &self,
        _session: &crate::gdk::HarnessSession,
        conversation: &Conversation,
        input: InferenceInput,
        _emit: &Emitter,
    ) -> Result<OperationResult<ConversationEffect>> {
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
