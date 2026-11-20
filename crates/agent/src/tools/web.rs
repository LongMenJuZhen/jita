//! webfetch / websearch 工具（对齐 opencode `tool/plugin/webfetch.ts` / `websearch.ts`）。
//! 离线或未配置搜索 provider 时明确失败，不挂住、不假装成功。

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Tool, ToolContext, ToolResult, arg_str, object};

pub struct WebFetchTool;

fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut chars = html.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push('\n');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    // 压缩多余空白但保留段落
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

impl Tool for WebFetchTool {
    fn name(&self) -> &'static str {
        "webfetch"
    }
    fn description(&self) -> &'static str {
        "抓取网页并转成纯文本（需要网络）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "url": {"type": "string"},
                "format": {"type": "string"}
            }),
            &["url"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        if !ctx.network {
            bail!("webfetch: 当前为离线模式（已禁用网络工具）");
        }
        let url = arg_str(args, "url")?;
        anyhow::ensure!(
            url.starts_with("http://") || url.starts_with("https://"),
            "webfetch: 只支持 http/https URL"
        );
        let _ = rustls::crypto::ring::default_provider().install_default();
        let agent = ureq::Agent::new_with_config(
            ureq::config::Config::builder().http_status_as_error(false).build(),
        );
        let mut resp = agent
            .get(url)
            .header("User-Agent", "jita-agent/0.1")
            .call()
            .with_context(|| format!("webfetch: 请求 {url} 失败"))?;
        let code = resp.status().as_u16();
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        if code / 100 != 2 {
            bail!("webfetch: HTTP {code}");
        }
        let text = if body.trim_start().starts_with('<') {
            html_to_text(&body)
        } else {
            body
        };
        let text: String = text.chars().take(100_000).collect();
        Ok(ToolResult::json(
            format!("webfetch {url}"),
            json!({ "url": url, "status": code, "text": text }),
            text.clone(),
        ))
    }
}

pub struct WebSearchTool;

impl Tool for WebSearchTool {
    fn name(&self) -> &'static str {
        "websearch"
    }
    fn description(&self) -> &'static str {
        "网络搜索（需要配置 JITA_WEBSEARCH_URL 搜索服务）"
    }
    fn parameters(&self) -> Value {
        object(json!({ "query": {"type": "string"} }), &["query"])
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        if !ctx.network {
            bail!("websearch: 当前为离线模式（已禁用网络工具）");
        }
        let query = arg_str(args, "query")?;
        let endpoint = std::env::var("JITA_WEBSEARCH_URL")
            .unwrap_or_default();
        if endpoint.is_empty() {
            bail!("websearch: 未配置搜索服务（JITA_WEBSEARCH_URL）；单机离线可用脚本模式代替");
        }
        let _ = rustls::crypto::ring::default_provider().install_default();
        let agent = ureq::Agent::new_with_config(
            ureq::config::Config::builder().http_status_as_error(false).build(),
        );
        let url = format!("{}?q={}", endpoint.trim_end_matches('/'), urlencode(query));
        let mut resp = agent
            .get(&url)
            .call()
            .with_context(|| format!("websearch: 请求 {endpoint} 失败"))?;
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        Ok(ToolResult::json(
            "websearch",
            json!({ "query": query, "raw": body }),
            body,
        ))
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_to_text_strips_tags_and_blank_lines() {
        let text = html_to_text("<html><body><h1>Title</h1><p>Hello  world</p></body></html>");
        assert_eq!(text, "Title\nHello  world");
    }

    #[test]
    fn offline_mode_fails_clearly() {
        let dir = std::env::temp_dir().join(format!("jita-web-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut ctx = ToolContext::new(dir.clone());
        ctx.network = false;
        let reg = super::super::Registry::all();
        assert!(reg
            .execute("webfetch", &json!({"url": "https://example.com"}), &ctx)
            .unwrap_err()
            .to_string()
            .contains("离线"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn webfetch_rejects_non_http_urls() {
        let dir = std::env::temp_dir().join(format!("jita-web-url-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolContext::new(dir.clone());
        let err = super::super::Registry::all()
            .execute("webfetch", &json!({"url": "file:///etc/passwd"}), &ctx)
            .unwrap_err();
        assert!(err.to_string().contains("http"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
