//! Cloudflare API 客户端（文档 13 阶段 5）。
//!
//! 端点依据 Cloudflare 官方 API（2026-11 核实）：
//! - `PUT /client/v4/accounts/{account_id}/workers/scripts/{script_name}`
//!   multipart/form-data：JSON `metadata` part + `index.js`（ES module，main_module）+
//!   `index_bg.wasm`（同名 part，由 index.js 里的 `import ... from "./index_bg.wasm"` 引用）；
//!   metadata 里声明 `main_module`、`durable_object_namespace` bindings 与
//!   `migrations`（new_sqlite_classes）。产物来自 `worker-build --release`（crates/worker/build）。
//! - `PUT .../secrets` 写 SETUP_TOKEN；`POST .../subdomain` 启用 workers.dev。
//! - `GET .../subdomain`、`GET/DELETE .../scripts/{name}`。
//!
//! **API Token 只在内存里**：不落盘、不写日志，`Drop` 时清空。

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub const DEFAULT_API_BASE: &str = "https://api.cloudflare.com/client/v4";

pub struct CfClient {
    token: String,
    account_id: String,
    api_base: String,
}

#[derive(Clone, Debug)]
pub struct DeployResult {
    pub url: String,
    pub worker_name: String,
}

impl CfClient {
    pub fn new(token: &str, account_id: &str, api_base: &str) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            token: token.to_owned(),
            account_id: account_id.to_owned(),
            api_base: api_base.trim_end_matches('/').to_owned(),
        }
    }

    fn agent() -> ureq::Agent {
        ureq::Agent::new_with_config(
            ureq::config::Config::builder()
                .http_status_as_error(false)
                .build(),
        )
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.api_base, path)
    }

    fn script_path(&self, name: &str, suffix: &str) -> String {
        format!("/accounts/{}/workers/scripts/{}{}", self.account_id, name, suffix)
    }

    fn call<B: serde::Serialize>(
        &self,
        method: &str,
        path: &str,
        body: Option<&B>,
        content_type: Option<&str>,
        raw: Option<Vec<u8>>,
    ) -> Result<(u16, Value)> {
        let agent = Self::agent();
        let url = self.url(path);
        let auth = format!("Bearer {}", self.token);
        let ct = content_type.unwrap_or("application/json");
        // ureq 3 的 GET/POST builder 是不同类型，按分支分别构造
        let result = match (method, raw, body) {
            ("GET", _, _) => agent.get(&url).header("Authorization", &auth).call(),
            ("DELETE", _, _) => agent.delete(&url).header("Authorization", &auth).call(),
            ("PUT", Some(bytes), _) => agent
                .put(&url)
                .header("Authorization", &auth)
                .header("Content-Type", ct)
                .send(bytes.as_slice()),
            ("POST", Some(bytes), _) => agent
                .post(&url)
                .header("Authorization", &auth)
                .header("Content-Type", ct)
                .send(bytes.as_slice()),
            ("PUT", None, Some(b)) => agent
                .put(&url)
                .header("Authorization", &auth)
                .header("Content-Type", ct)
                .send_json(b),
            ("POST", None, Some(b)) => agent
                .post(&url)
                .header("Authorization", &auth)
                .header("Content-Type", ct)
                .send_json(b),
            _ => bail!("不支持的 HTTP 方法/请求体组合：{method}"),
        };
        let mut resp = result.with_context(|| format!("{method} {path}"))?;
        let code = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or(json!({"raw": text}));
        Ok((code, value))
    }

    /// 列出账号（多个账号时界面让用户选）。
    pub fn list_accounts(&self) -> Result<Vec<String>> {
        let (code, v) = self.call::<Value>("GET", "/accounts", None, None, None)?;
        if code != 200 {
            bail!("列出账号失败（HTTP {code}）：{v}");
        }
        Ok(v["result"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .filter_map(|a| a["id"].as_str().map(str::to_owned))
            .collect())
    }

    fn subdomain(&self) -> Result<String> {
        let (code, v) = self.call::<Value>(
            "GET",
            &format!("/accounts/{}/workers/subdomain", self.account_id),
            None,
            None,
            None,
        )?;
        let name = v["result"]["subdomain"].as_str().unwrap_or_default();
        if code == 200 && !name.is_empty() {
            Ok(name.to_owned())
        } else {
            // 子域需要用户在 Cloudflare 控制台注册一次，API 代办不了
            bail!("账号尚未启用 workers.dev 子域，请在控制台启用一次（HTTP {code}）")
        }
    }

    /// 上传 Worker：multipart metadata + index.js（ES module）+ index_bg.wasm。
    pub fn upload_script(&self, name: &str, index_js: &[u8], wasm: &[u8]) -> Result<()> {
        let boundary = format!("jita-cf-{}", std::process::id());
        let metadata = json!({
            "main_module": "index.js",
            "compatibility_date": "2026-01-01",
            "bindings": [
                {"type": "durable_object_namespace", "name": "SESSION_DO", "class_name": "SessionDo"},
                {"type": "durable_object_namespace", "name": "POOL_DO", "class_name": "PoolDo"}
            ],
            // 真实 API 要求 migrations 是对象（单步迁移），不是数组；
            // 数组形式会返回 10021 "cannot unmarshal array"。
            "migrations": {
                "new_tag": "v1",
                "new_sqlite_classes": ["SessionDo", "PoolDo"]
            }
        });
        let body = multipart(&boundary, &metadata.to_string(), index_js, wasm);
        let ct = format!("multipart/form-data; boundary={boundary}");
        let (code, v) = self.call::<Value>(
            "PUT",
            &self.script_path(name, ""),
            None,
            Some(&ct),
            Some(body),
        )?;
        if code / 100 != 2 {
            bail!("上传 Worker 失败（HTTP {code}）：{v}");
        }
        Ok(())
    }

    /// 写一次性 SETUP_TOKEN（Worker secret）。
    pub fn put_setup_token(&self, name: &str, setup_token: &str) -> Result<()> {
        let body = json!({
            "name": "SETUP_TOKEN",
            "text": setup_token,
            "type": "secret_text"
        });
        let (code, v) = self.call(
            "PUT",
            &self.script_path(name, "/secrets"),
            Some(&body),
            None,
            None,
        )?;
        if code / 100 != 2 {
            bail!("写入 SETUP_TOKEN 失败（HTTP {code}）：{v}");
        }
        Ok(())
    }

    pub fn enable_subdomain(&self, name: &str) -> Result<()> {
        let body = json!({"enabled": true, "previews_enabled": true});
        let (code, v) = self.call(
            "POST",
            &self.script_path(name, "/subdomain"),
            Some(&body),
            None,
            None,
        )?;
        if code / 100 != 2 {
            bail!("启用 workers.dev 失败（HTTP {code}）：{v}");
        }
        Ok(())
    }

    /// 完整部署：上传 → 写 secret → 启用子域 → 拼出 URL。
    pub fn deploy(
        &self,
        name: &str,
        index_js: &[u8],
        wasm: &[u8],
        setup_token: &str,
    ) -> Result<DeployResult> {
        self.upload_script(name, index_js, wasm)?;
        self.put_setup_token(name, setup_token)?;
        self.enable_subdomain(name)?;
        let subdomain = self.subdomain()?;
        Ok(DeployResult {
            url: format!("https://{name}.{subdomain}.workers.dev"),
            worker_name: name.to_owned(),
        })
    }

    pub fn script_exists(&self, name: &str) -> Result<bool> {
        let (code, _) = self.call::<Value>("GET", &self.script_path(name, ""), None, None, None)?;
        Ok(code == 200)
    }

    pub fn delete_script(&self, name: &str) -> Result<()> {
        let (code, v) = self.call::<Value>("DELETE", &self.script_path(name, ""), None, None, None)?;
        if code / 100 != 2 {
            bail!("销毁 coordinator 失败（HTTP {code}）：{v}");
        }
        Ok(())
    }
}

impl Drop for CfClient {
    fn drop(&mut self) {
        // Token 不落盘、不进日志；用完清空内存里的这份
        self.token.clear();
        self.token.shrink_to_fit();
    }
}

fn multipart(boundary: &str, metadata: &str, index_js: &[u8], wasm: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"metadata\"\r\n\
             Content-Type: application/json\r\n\r\n{metadata}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"index.js\"; \
             filename=\"index.js\"\r\nContent-Type: application/javascript+module\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(index_js);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"index_bg.wasm\"; \
             filename=\"index_bg.wasm\"\r\nContent-Type: application/wasm\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wasm);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}
