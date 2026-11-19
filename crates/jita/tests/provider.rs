//! 真实模型调用验收：用 goose-providers 的 OpenAI-compatible Provider
//! 真正发起 HTTP 请求，模型返回的 tool_calls 由 GDK ToolOperation 执行，
//! 结果落进同一份会话日志（替换 ScriptedInference 的生产路径）。
//!
//! 端点用本地 OpenAI-compatible mock（不需要真实 API key）；接真实模型只需
//! 用户提供 JITA_PROVIDER_BASE_URL / JITA_PROVIDER_API_KEY / JITA_PROVIDER_MODEL。

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn read_http_request(stream: &mut TcpStream) -> Result<()> {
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
    Ok(())
}

/// 起一个最小的 OpenAI-compatible 非流式端点；每次请求返回一个 write_file 工具调用。
fn spawn_mock_provider() -> Result<(String, Arc<AtomicUsize>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if read_http_request(&mut stream).is_err() {
                continue;
            }
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let arguments = serde_json::to_string(&json!({
                "path": format!("model-step-{n}.txt"),
                "content": format!("model said {n}\n"),
            }))
            .unwrap();
            let body = json!({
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
            });
            let text = serde_json::to_string(&body).unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                text.len(),
                text
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    Ok((format!("http://{addr}"), calls))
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
fn m0_real_provider_http_calls_drive_the_agent_loop() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "jita-provider-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir: PathBuf = root.join("sessions");
    let ws: PathBuf = root.join("workspace");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;
    let dir_s = dir.to_str().unwrap().to_owned();
    let ws_s = ws.to_str().unwrap().to_owned();

    let (base_url, calls) = spawn_mock_provider()?;
    let envs = vec![
        ("JITA_PROVIDER_BASE_URL", base_url.clone()),
        ("JITA_PROVIDER_MODEL", "mock-model".to_owned()),
        ("JITA_PROVIDER_API_KEY", "test-key".to_owned()),
    ];

    // --provider：推理 step 换成 goose-providers 的真实 HTTP 调用
    let run = cli_json(
        &[
            "dev", "agent-run",
            "--session",
            "p1",
            "--dir",
            &dir_s,
            "--workspace",
            &ws_s,
            "--steps",
            "3",
            "--provider",
        ],
        &envs,
    )?;
    assert_eq!(run["tool_calls"].as_u64(), Some(3), "应执行 3 个模型发起的工具调用");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "应真的向模型端点发了 3 次 HTTP 请求（不是脚本推理）"
    );

    // 会话日志里每个调用 1 意图 + 1 完成，来自模型返回的 tool request id
    let v = cli_json(&["dev", "replay", "--session", "p1", "--dir", &dir_s], &[])?;
    assert_eq!(v["chain_valid"], true);
    assert_eq!(v["results"].as_object().unwrap().len(), 3);
    for n in 0..3 {
        let key = format!("call-{n}");
        assert_eq!(v["intents"][&key], 1, "{key} 的意图记录应唯一");
        assert_eq!(v["results"][&key], 1, "{key} 的完成记录应唯一");
        assert_eq!(
            std::fs::read_to_string(ws.join(format!("model-step-{n}.txt")))
                .with_context(|| format!("模型要求写的 model-step-{n}.txt 缺失"))?,
            format!("model said {n}\n"),
            "工具参数应来自模型响应而不是脚本"
        );
    }

    // 时间线里的 assistant 消息应带模型返回的 toolRequest
    let tui = Command::new(bin())
        .args(["dev", "tui", "--session", "p1", "--dir", &dir_s])
        .output()?;
    let timeline = String::from_utf8_lossy(&tui.stdout);
    assert!(
        timeline.contains("toolRequest") && timeline.contains("call-0"),
        "会话日志里应保留模型返回的原始 tool request"
    );

    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "真实 provider 验收通过：3 次 OpenAI-compatible HTTP 调用，\
         模型返回的 3 个 tool_calls 由 GDK 执行并写入同一份会话日志"
    );
    Ok(())
}
