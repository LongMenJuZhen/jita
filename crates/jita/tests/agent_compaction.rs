//! 文档 15 阶段 I：运行时自动 compaction + 域化 hooks 的端到端验收。
//!
//! 架构：自动压缩只在「发给模型的请求」边界（ProviderInference::infer）做，
//! 日志与状态机语义完全不变（日志仍是唯一真相）。脚本模式走
//! ScriptedInference（依赖 conversation 的 tool_request 计数推进），完全不
//! 折叠、零回归——事实上也就不可能死循环。opt-in 默认关闭。

use anyhow::Result;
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
        "jita-agent-compact-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// 读取一个完整 HTTP 请求，返回 body 字符串（供断言压缩摘要是否到达请求边界）。
fn read_request_body(stream: &mut TcpStream) -> Result<String> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            anyhow::bail!("连接提前关闭");
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
    let content_length = head
        .lines()
        .find_map(|l| {
            l.strip_prefix("content-length:")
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
    let end = (header_end + content_length).min(buf.len());
    Ok(String::from_utf8_lossy(&buf[header_end..end]).to_string())
}

/// OpenAI-compatible mock：每次返回一个 write_file tool_call；
/// 把收到的请求 body 收集起来（可断言折叠摘要是否出现在请求里）。
fn spawn_recording_provider(
    bodies: Arc<Mutex<Vec<String>>>,
) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let counter = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let body = match read_request_body(&mut stream) {
                Ok(b) => b,
                Err(_) => continue,
            };
            bodies.lock().unwrap().push(body);
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let arguments = serde_json::to_string(&json!({
                "path": format!("model-step-{n}.txt"),
                "content": format!("model said {n}\n"),
            }))
            .unwrap();
            let resp = json!({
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
            let text = serde_json::to_string(&resp).unwrap();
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
    Ok(format!("http://{addr}"))
}

fn replay(root: &std::path::Path) -> Result<Value> {
    let out = Command::new(bin())
        .args(["dev", "replay", "--session", "s1", "--dir",
               root.join("sessions").to_str().unwrap()])
        .env("HOME", root.join("home"))
        .output()?;
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// 脚本模式默认关闭：日志干净、链有效、工具照常执行。
#[test]
fn scripted_mode_is_clean_by_default() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    let out = Command::new(bin())
        .args(["dev", "agent-run", "--session", "s1", "--dir",
               sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
               "--steps", "3"])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 3);
    let v = replay(&root)?;
    assert_eq!(v["chain_valid"], true);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// 回归防护：脚本模式即使开启压缩配置，也绝不折叠历史（否则
/// ScriptedInference 的 tool_request 计数会永远变小 → 死循环）。
/// 会话必须正常完成、链有效、工具数正确、日志里没有压缩记录。
#[test]
fn scripted_mode_never_folds_even_when_compaction_enabled() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    let out = Command::new(bin())
        .args(["dev", "agent-run", "--session", "s1", "--dir",
               sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
               "--steps", "3"])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .env("JITA_COMPACT_AUTO", "1")
        .env("JITA_COMPACT_MAX_CHARS", "1")
        .env("JITA_COMPACT_KEEP", "1")
        .env("JITA_AGENT_HOOKS", "1")
        .output()?;
    assert!(out.status.success(), "脚本模式不应被压缩干扰：{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 3, "工具计数不得因折叠变小");
    let v = replay(&root)?;
    assert_eq!(v["chain_valid"], true);
    assert_eq!(v["intents"].as_object().unwrap().len(), 3);
    assert_eq!(v["results"].as_object().unwrap().len(), 3);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// provider 请求边界：开启压缩后，发给模型的请求里必须出现折叠摘要
/// （`<compaction>` 标记），且会话日志仍完整、链有效、工具照常执行。
#[test]
fn provider_request_boundary_folds_context_when_enabled() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let base = spawn_recording_provider(bodies.clone())?;

    let out = Command::new(bin())
        .args(["dev", "agent-run", "--session", "s1", "--dir",
               sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
               "--steps", "4", "--provider"])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .env("JITA_PROVIDER_BASE_URL", &base)
        .env("JITA_PROVIDER_MODEL", "mock-model")
        .env("JITA_COMPACT_AUTO", "1")
        .env("JITA_COMPACT_MAX_CHARS", "1")
        .env("JITA_COMPACT_KEEP", "1")
        .output()?;
    assert!(out.status.success(), "provider 会话失败：{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 4, "折叠请求不影响工具执行：{report}");

    // 可见证据：至少有一次发给模型的请求里带有折叠摘要标记
    let captured = bodies.lock().unwrap().clone();
    assert!(!captured.is_empty(), "mock 端点应收到请求");
    assert!(
        captured.iter().any(|b| b.contains("<compaction>")),
        "开启压缩后请求应含 <compaction> 摘要；收到 {} 次请求",
        captured.len()
    );
    // 日志仍是唯一真相：链有效、意图/完成记录齐全
    let v = replay(&root)?;
    assert_eq!(v["chain_valid"], true);
    assert_eq!(v["intents"].as_object().unwrap().len(), 4);
    assert_eq!(v["results"].as_object().unwrap().len(), 4);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// 默认关闭：provider 模式不压缩时，请求里不应出现 <compaction>。
#[test]
fn provider_request_has_no_compaction_when_disabled() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let base = spawn_recording_provider(bodies.clone())?;
    let out = Command::new(bin())
        .args(["dev", "agent-run", "--session", "s1", "--dir",
               sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
               "--steps", "3", "--provider"])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .env("JITA_PROVIDER_BASE_URL", &base)
        .env("JITA_PROVIDER_MODEL", "mock-model")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let captured = bodies.lock().unwrap().clone();
    assert!(!captured.is_empty());
    assert!(
        captured.iter().all(|b| !b.contains("<compaction>")),
        "默认不应压缩请求"
    );
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// config.toml 的 [compaction] 也能驱动 provider 请求边界折叠。
#[test]
fn config_toml_compaction_drives_provider_folding() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let cfg = root.join("cfg");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&cfg)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    std::fs::write(
        cfg.join("config.toml"),
        "[compaction]\nauto = true\nmax_chars = 1\nkeep = 1\n",
    )?;
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let base = spawn_recording_provider(bodies.clone())?;
    let out = Command::new(bin())
        .args(["dev", "agent-run", "--session", "s1", "--dir",
               sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
               "--steps", "4", "--provider"])
        .env("HOME", &home)
        .env("JITA_CONFIG_DIR", &cfg)
        .env("JITA_AGENT", "build")
        .env("JITA_PROVIDER_BASE_URL", &base)
        .env("JITA_PROVIDER_MODEL", "mock-model")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let captured = bodies.lock().unwrap().clone();
    assert!(
        captured.iter().any(|b| b.contains("<compaction>")),
        "config.toml 应驱动请求边界折叠（{} 次请求）",
        captured.len()
    );
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
