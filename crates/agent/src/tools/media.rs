//! 生成类工具：image-generate / video-generate
//! （对齐 opencode `tool/plugin/{image-generate,video-generate}.ts`）。
//! 未配置服务端点时明确失败——单机离线不假装能生成。

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Tool, ToolContext, ToolResult, arg_str, object};

fn generate(kind: &str, env_key: &str, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    if !ctx.network {
        bail!("{kind}: 当前为离线模式（已禁用网络工具）");
    }
    let endpoint = std::env::var(env_key).unwrap_or_default();
    if endpoint.is_empty() {
        bail!("{kind}: 未配置生成服务（{env_key}）；单机离线可用脚本模式代替");
    }
    let prompt = arg_str(args, "prompt")?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let agent = ureq::Agent::new_with_config(
        ureq::config::Config::builder().http_status_as_error(false).build(),
    );
    let mut resp = agent
        .post(&endpoint)
        .send_json(&json!({ "prompt": prompt, "kind": kind }))
        .with_context(|| format!("{kind}: 请求 {endpoint} 失败"))?;
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    Ok(ToolResult::json(
        kind,
        json!({ "prompt": prompt, "raw": body, "kind": kind }),
        body,
    ))
}

pub struct ImageGenerateTool;

impl Tool for ImageGenerateTool {
    fn name(&self) -> &'static str {
        "image-generate"
    }
    fn description(&self) -> &'static str {
        "按提示词生成图片（需要 JITA_IMAGE_API 服务）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({ "prompt": {"type": "string"}, "size": {"type": "string"} }),
            &["prompt"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        generate(self.name(), "JITA_IMAGE_API", args, ctx)
    }
}

pub struct VideoGenerateTool;

impl Tool for VideoGenerateTool {
    fn name(&self) -> &'static str {
        "video-generate"
    }
    fn description(&self) -> &'static str {
        "按提示词生成视频（需要 JITA_VIDEO_API 服务）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({ "prompt": {"type": "string"}, "duration": {"type": "integer"} }),
            &["prompt"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        generate(self.name(), "JITA_VIDEO_API", args, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_without_provider_fails_clearly() {
        let dir = std::env::temp_dir().join(format!("jita-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolContext::new(dir.clone());
        let reg = super::super::Registry::all();
        let err = reg
            .execute("image-generate", &json!({"prompt": "a cat"}), &ctx)
            .unwrap_err();
        assert!(err.to_string().contains("未配置"));
        let err = reg
            .execute("video-generate", &json!({"prompt": "a cat"}), &ctx)
            .unwrap_err();
        assert!(err.to_string().contains("未配置"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
