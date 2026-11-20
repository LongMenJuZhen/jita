//! 文档 13 阶段 5：`jita cloud` 端到端验证。
//!
//! 用本地 HTTP 模拟 Cloudflare API（不依赖真实账号/Token），检查请求端点、
//! Authorization、multipart metadata（DO bindings / wasm module / migrations）、
//! secret 与子域启用；再验证无 Token / 无 bundle 时命令明确跳过。

use anyhow::Result;
use jita::cloud::deploy::CfClient;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tiny_http::{Response, Server};

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    auth: String,
    content_type: String,
    body: String,
}

fn mock_cf_api() -> (String, Arc<Mutex<Vec<Recorded>>>, std::thread::JoinHandle<()>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let port = match server.server_addr() {
        tiny_http::ListenAddr::IP(addr) => addr.port(),
        _ => panic!("模拟 API 应绑定在 TCP 端口"),
    };
    let records = Arc::new(Mutex::new(Vec::new()));
    let sink = records.clone();
    let handle = std::thread::spawn(move || {
        for mut req in server.incoming_requests() {
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);
            let auth = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("authorization"))
                .map(|h| h.value.as_str().to_owned())
                .unwrap_or_default();
            let content_type = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("content-type"))
                .map(|h| h.value.as_str().to_owned())
                .unwrap_or_default();
            sink.lock().unwrap().push(Recorded {
                method: format!("{:?}", req.method()).to_uppercase(),
                path: req.url().to_owned(),
                auth,
                content_type,
                body: body.chars().take(4096).collect(),
            });
            let response = if req.url().ends_with("/subdomain") && req.method() == &tiny_http::Method::Get {
                json!({"success": true, "result": {"subdomain": "mysub"}})
            } else if req.url() == "/accounts" {
                json!({"success": true, "result": [{"id": "acc"}]})
            } else {
                json!({"success": true, "result": {}})
            };
            let _ = req.respond(
                Response::from_string(response.to_string())
                    .with_header(tiny_http::Header::from_bytes(
                        &b"Content-Type"[..],
                        &b"application/json"[..],
                    ).unwrap()),
            );
        }
    });
    (format!("http://127.0.0.1:{port}"), records, handle)
}

#[test]
fn cloud_deploy_sends_correct_api_requests() -> Result<()> {
    let (base, records, _handle) = mock_cf_api();
    let client = CfClient::new("tok", "acc", &base);
    let result = client.deploy("jita-coordinator", b"export default {};", b"\0asm", "setup-secret")?;
    assert_eq!(result.url, "https://jita-coordinator.mysub.workers.dev");

    let all = records.lock().unwrap().clone();
    let upload = all
        .iter()
        .find(|r| r.method == "PUT" && r.path == "/accounts/acc/workers/scripts/jita-coordinator")
        .expect("应有上传 Worker 的 PUT 请求");
    assert_eq!(upload.auth, "Bearer tok");
    assert!(upload.content_type.starts_with("multipart/form-data"), "上传应为 multipart");
    for needle in [
        "main_module",
        "main.js",
        "durable_object_namespace",
        "SESSION_DO",
        "POOL_DO",
        "wasm_module",
        "coordinator.wasm",
        "new_sqlite_classes",
        "\0asm",
        "application/javascript+module",
    ] {
        assert!(upload.body.contains(needle), "multipart 缺少 {needle}");
    }
    assert!(
        all.iter().any(|r| r.method == "PUT"
            && r.path.ends_with("/secrets")
            && r.body.contains("SETUP_TOKEN")),
        "应写入一次性 SETUP_TOKEN"
    );
    assert!(
        all.iter().any(|r| r.method == "POST" && r.path.ends_with("/subdomain")),
        "应启用 workers.dev 子域"
    );
    client.delete_script("jita-coordinator")?;
    assert!(
        records.lock().unwrap().iter().any(|r| r.method == "DELETE"
            && r.path == "/accounts/acc/workers/scripts/jita-coordinator"),
        "销毁应发 DELETE"
    );
    Ok(())
}

#[test]
fn cloud_commands_skip_cleanly_without_token_or_config() -> Result<()> {
    let root = PathBuf::from(format!("/tmp/jita-cloud-skip-{}-{}", std::process::id(), "x"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)?;

    // 无 Token：明确跳过，不假装有账号
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["cloud", "deploy"])
        .env("HOME", &root)
        .env("JITA_COORDINATOR_CONFIG", root.join("none.toml"))
        .env_remove("JITA_CF_API_TOKEN")
        .env_remove("JITA_COORDINATOR_URL")
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "跳过也应正常退出: {text}");
    assert!(text.contains("跳过"), "应说明跳过原因: {text}");

    // 未配置 coordinator：status 明确说单机
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["cloud", "status"])
        .env("HOME", &root)
        .env("JITA_COORDINATOR_CONFIG", root.join("none.toml"))
        .env_remove("JITA_COORDINATOR_URL")
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["mode"], "single");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
