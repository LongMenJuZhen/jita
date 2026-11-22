//! W3 速度指标 + 模型不可用时降级。
//!
//! 全部用本地 OpenAI-compatible mock 端点：
//! - 主端点返回 503 / 连接被拒时，本回合切到 fallback，并在会话日志留下结构化降级记录；
//! - 指标里的模型往返次数等于 mock 实际收到的请求数；
//! - `jita status` 的 JSON 会话列表带指标字段；
//! - title/summary/compact 的 `small_model` 路由真的把请求发到了小模型。
//!
//! 不访问真实云端模型。

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-metrics-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// 读一个完整的 HTTP 请求，返回 body（mock 需要看模型名）。
fn read_http_request(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            anyhow::bail!("连接提前关闭");
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
    let content_length = head
        .lines()
        .find_map(|line| {
            line.strip_prefix("content-length:")
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Ok(buf[header_end..].to_vec())
}

#[derive(Clone)]
enum Reply {
    /// 返回指定 HTTP 错误码（模拟主端点 503 / 429 等）。
    Status(u16),
    /// 返回一个 write_file 工具调用（模拟可用的模型）。
    ToolCall,
    /// 返回纯文本内容（给 title / summary / compact 用）。
    Text(String),
}

/// 起一个最小 OpenAI-compatible 非流式端点，记录请求次数与请求里的模型名。
fn spawn_mock(reply: Reply) -> Result<(String, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let models = Arc::new(Mutex::new(Vec::new()));
    let counter = calls.clone();
    let seen_models = models.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let body = match read_http_request(&mut stream) {
                Ok(b) => b,
                Err(_) => continue,
            };
            let n = counter.fetch_add(1, Ordering::SeqCst);
            if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                if let Some(model) = v["model"].as_str() {
                    seen_models.lock().unwrap().push(model.to_owned());
                }
            }
            let (status, text) = match &reply {
                Reply::Status(code) => (
                    *code,
                    json!({"error": {"message": format!("mock {code}")}}).to_string(),
                ),
                Reply::ToolCall => {
                    let arguments = serde_json::to_string(&json!({
                        "path": format!("model-step-{n}.txt"),
                        "content": format!("model said {n}\n"),
                    }))
                    .unwrap();
                    (
                        200,
                        json!({
                            "id": format!("chatcmpl-{n}"),
                            "object": "chat.completion",
                            "created": 0,
                            "model": "mock-model",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": Value::Null,
                                    "tool_calls": [{
                                        "id": format!("call-{n}"),
                                        "type": "function",
                                        "function": {"name": "write_file", "arguments": arguments},
                                    }],
                                },
                                "finish_reason": "tool_calls",
                            }],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                        })
                        .to_string(),
                    )
                }
                Reply::Text(content) => (
                    200,
                    json!({
                        "id": "chatcmpl-text",
                        "object": "chat.completion",
                        "created": 0,
                        "model": "mock-small",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": content},
                            "finish_reason": "stop",
                        }],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                    })
                    .to_string(),
                ),
            };
            let reason = match status {
                200 => "OK",
                503 => "Service Unavailable",
                _ => "Error",
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                text.len(),
                text
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    Ok((format!("http://{addr}"), calls, models))
}

fn cli_json(args: &[&str], envs: &[(&str, String)]) -> Result<Value> {
    let mut cmd = Command::new(bin());
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output()?;
    anyhow::ensure!(
        out.status.success(),
        "命令 {:?} 失败: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

#[test]
fn m0_fallback_to_local_mock_and_metrics_match_requests() -> Result<()> {
    let root = tmp();
    let dir = root.join("sessions");
    let ws = root.join("workspace");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;
    let dir_s = dir.to_str().unwrap();

    // 主端点永远 503，fallback 返回可执行的工具调用。
    let (primary_url, primary_calls, _) = spawn_mock(Reply::Status(503))?;
    let (fallback_url, fallback_calls, _) = spawn_mock(Reply::ToolCall)?;
    let envs = vec![
        ("JITA_PROVIDER_BASE_URL", primary_url.clone()),
        ("JITA_PROVIDER_MODEL", "primary-model".to_owned()),
        ("JITA_PROVIDER_API_KEY", "test-key".to_owned()),
        ("JITA_PROVIDER_FALLBACK_BASE_URL", fallback_url.clone()),
        ("JITA_PROVIDER_FALLBACK_MODEL", "fallback-model".to_owned()),
        // goose 内部重试默认指数退避；测试只关心请求次数，跳过等待。
        ("GOOSE_PROVIDER_SKIP_BACKOFF", "1".to_owned()),
    ];

    let run = cli_json(
        &[
            "dev",
            "agent-run",
            "--session",
            "p1",
            "--dir",
            dir_s,
            "--workspace",
            ws.to_str().unwrap(),
            "--steps",
            "1",
            "--provider",
        ],
        &envs,
    )?;
    assert_eq!(run["tool_calls"].as_u64(), Some(1), "降级后应继续执行工具：{run}");
    // goose 的 OpenAI provider 内部会对 5xx 重试，所以主端点可能收到多次请求；
    // 这里只要求「真的发过」，再用总请求数对齐指标。
    assert!(
        primary_calls.load(Ordering::SeqCst) >= 1,
        "主端点应真的收到请求"
    );
    assert!(
        fallback_calls.load(Ordering::SeqCst) >= 1,
        "主端点 503 后应切到 fallback 端点"
    );

    let requests = primary_calls.load(Ordering::SeqCst) + fallback_calls.load(Ordering::SeqCst);
    assert_eq!(
        run["metrics"]["model_round_trips"].as_u64(),
        Some(requests as u64),
        "指标里的模型往返次数应等于 mock 实际收到的请求数：{run}"
    );
    assert_eq!(run["metrics"]["tool_calls"].as_u64(), Some(1));

    // 会话日志里有一条结构化降级记录，写清原因与端点。
    let rp = jita_core::session_log::replay(&jita_core::log_path(&dir, "p1"))?;
    let fallback = rp
        .records
        .iter()
        .find(|r| {
            r.kind == jita_protocol::RecordKind::ClientInstruction
                && r.payload.get("provider_fallback").is_some()
        })
        .context("会话日志缺少降级记录")?;
    let fb = &fallback.payload["provider_fallback"];
    assert_eq!(fb["reason"], "server_error");
    assert_eq!(fb["from"], "primary-model");
    assert_eq!(fb["to"], "fallback-model");
    assert_eq!(fb["from_base_url"], primary_url);
    assert_eq!(fb["to_base_url"], fallback_url);
    assert!(
        fb["detail"].as_str().is_some_and(|d| !d.is_empty()),
        "降级记录应带原因详情"
    );

    // 日志里最后一份指标快照同样等于实际请求数。
    let logged = rp
        .records
        .iter()
        .rev()
        .find_map(|r| r.metrics)
        .context("会话日志缺少指标快照")?;
    assert_eq!(logged.model_round_trips, requests as u64);
    assert_eq!(logged.tool_calls, 1);
    // 本地 mock 很快，毫秒取整可能是 0；只确认耗时被记录且不超过任务总耗时。
    assert!(
        logged.model_duration_ms <= logged.task_duration_ms,
        "模型累计耗时应落在任务总耗时内：{logged:?}"
    );

    // `jita status` 的 JSON 会话列表能看到指标。
    let status = cli_json(&["status", "--dir", dir_s], &[])?;
    let session = status["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == "p1")
        .context("status 输出缺少 p1 会话")?;
    assert_eq!(
        session["metrics"]["model_round_trips"].as_u64(),
        Some(requests as u64)
    );
    assert_eq!(session["metrics"]["tool_calls"].as_u64(), Some(1));
    assert!(
        session["metrics"]["task_duration_ms"].as_u64().is_some(),
        "status 应包含任务总耗时：{session}"
    );

    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "降级验收通过：主端点 503 → fallback 成功；往返 {} 次与 mock 请求数一致，日志含降级记录，status 带指标",
        requests
    );
    Ok(())
}

#[test]
fn m0_small_model_routes_title_through_configured_model() -> Result<()> {
    let root = tmp();
    let dir = root.join("sessions");
    let ws = root.join("workspace");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;
    let dir_s = dir.to_str().unwrap();

    // 先用脚本模式造一份会话日志（不涉及模型）。
    let out = Command::new(bin())
        .args([
            "dev",
            "agent-run",
            "--session",
            "s1",
            "--dir",
            dir_s,
            "--workspace",
            ws.to_str().unwrap(),
            "--steps",
            "1",
        ])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "脚本模式跑会话失败：{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let (base_url, calls, models) = spawn_mock(Reply::Text("本地小模型标题".into()))?;
    let envs = vec![
        ("JITA_PROVIDER_BASE_URL", base_url),
        ("JITA_PROVIDER_MODEL", "primary-model".to_owned()),
        ("JITA_PROVIDER_SMALL_MODEL", "small-model".to_owned()),
    ];
    let title = cli_json(
        &["agent", "title", "--session", "s1", "--dir", dir_s, "--model"],
        &envs,
    )?;
    assert_eq!(title["source"], "model");
    assert_eq!(title["model"], "small-model");
    assert_eq!(title["title"], "本地小模型标题");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        models.lock().unwrap().as_slice(),
        ["small-model"],
        "title 的模型请求应使用 small_model"
    );

    let _ = std::fs::remove_dir_all(&root);
    eprintln!("小模型路由验收通过：title 请求发给了配置的 small_model");
    Ok(())
}

/// 取一个当前无人监听的本地端口，用来模拟主端点连接被拒。
fn unused_local_url() -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    drop(listener);
    Ok(format!("http://{addr}"))
}

#[test]
fn m0_fallback_when_primary_connection_refused() -> Result<()> {
    let root = tmp();
    let dir = root.join("sessions");
    let ws = root.join("workspace");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;
    let dir_s = dir.to_str().unwrap();

    // 主端点端口无人监听 → 连接被拒；fallback 正常返回工具调用。
    let primary_url = unused_local_url()?;
    let (fallback_url, fallback_calls, _) = spawn_mock(Reply::ToolCall)?;
    let envs = vec![
        ("JITA_PROVIDER_BASE_URL", primary_url.clone()),
        ("JITA_PROVIDER_MODEL", "primary-model".to_owned()),
        ("JITA_PROVIDER_FALLBACK_BASE_URL", fallback_url.clone()),
        ("JITA_PROVIDER_FALLBACK_MODEL", "fallback-model".to_owned()),
        ("GOOSE_PROVIDER_SKIP_BACKOFF", "1".to_owned()),
    ];

    let run = cli_json(
        &[
            "dev",
            "agent-run",
            "--session",
            "p2",
            "--dir",
            dir_s,
            "--workspace",
            ws.to_str().unwrap(),
            "--steps",
            "1",
            "--provider",
        ],
        &envs,
    )?;
    assert_eq!(
        run["tool_calls"].as_u64(),
        Some(1),
        "主端点拒连后应切到 fallback 并继续执行工具：{run}"
    );
    assert!(
        fallback_calls.load(Ordering::SeqCst) >= 1,
        "连接被拒后应切到 fallback 端点"
    );

    let rp = jita_core::session_log::replay(&jita_core::log_path(&dir, "p2"))?;
    let fallback = rp
        .records
        .iter()
        .find(|r| {
            r.kind == jita_protocol::RecordKind::ClientInstruction
                && r.payload.get("provider_fallback").is_some()
        })
        .context("会话日志缺少降级记录")?;
    let fb = &fallback.payload["provider_fallback"];
    assert_eq!(fb["reason"], "network", "断连应记为 network：{fb}");
    assert_eq!(fb["from_base_url"], primary_url);
    assert_eq!(fb["to_base_url"], fallback_url);

    // 拒连的尝试也会触发 HTTP 请求构造，因此指标是「尝试往返 + fallback 成功请求」；
    // 至少覆盖到 fallback 的真实请求，且与日志快照一致。
    let logged = rp
        .records
        .iter()
        .rev()
        .find_map(|r| r.metrics)
        .context("会话日志缺少指标快照")?;
    assert!(
        logged.model_round_trips >= fallback_calls.load(Ordering::SeqCst) as u64,
        "往返次数应覆盖 fallback 的真实请求：{logged:?}"
    );
    assert_eq!(
        run["metrics"]["model_round_trips"].as_u64(),
        Some(logged.model_round_trips),
        "GdkReport 指标应与日志快照一致：{run}"
    );

    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "连接拒绝验收通过：主端点拒连 → fallback 成功；日志原因 network，指标 {} 次",
        logged.model_round_trips
    );
    Ok(())
}
