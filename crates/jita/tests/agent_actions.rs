//! 文档 15 阶段 L：opencode 精确子工具族经 codemode 编排真实执行的端到端验收。
//!
//! 阶段 L 把 `worktree_*` / `list_mcp_*` / `models` / `session_read` 做成真实
//! 动作（不再是返回契约/登记记录），并用
//! `Policy.direct=false` 把它们排除出主模型工具清单（对齐 opencode：命名空间
//! 子工具不由主模型直接调用，而经 codemode catalog 编排）。这样 0.8b 小模型
//! 面对的核心工具集保持稳定（M0 零回归）。
//!
//! 本测试用 provider mock 返回一个 `codemode` 调用（direct 工具），其调用计划
//! 编排 `worktree_create`，验证：
//! - GDK 执行 codemode → codemode 真实执行计划里的命名空间子工具（不是空转）；
//! - 副作用真实落在工作区（git worktree 目录创建）；
//! - 会话日志的意图/完成记录与链完整。

use anyhow::Result;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-actions-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn read_body(stream: &mut TcpStream) -> Result<()> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let hdr = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            anyhow::bail!("连接提前关闭");
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..hdr]).to_ascii_lowercase();
    let len = head
        .lines()
        .find_map(|l| {
            l.strip_prefix("content-length:")
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    while buf.len() < hdr + len {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(())
}

/// OpenAI-compatible mock：每次返回一个 `codemode` 调用，计划编排 worktree_create。
fn spawn_provider() -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if read_body(&mut stream).is_err() {
                continue;
            }
            let arguments = serde_json::to_string(&json!({
                "intent": "建一个 worktree",
                "calls": [{
                    "tool": "worktree_create",
                    "args": {"name": "via-e2e"},
                }],
            }))
            .unwrap();
            let body = json!({
                "id": "chatcmpl-0",
                "object": "chat.completion",
                "created": 0,
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": Value::Null,
                        "tool_calls": [{
                            "id": "call-0",
                            "type": "function",
                            "function": {"name": "codemode", "arguments": arguments},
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
    Ok(format!("http://{addr}"))
}

/// 命名空间子工具经 codemode 编排真实执行：git worktree 真创建、链完整。
#[test]
fn namespaced_subtool_executes_via_codemode_with_real_side_effect() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    // worktree_create 需要真实 git 仓库与一个 HEAD。
    assert!(Command::new("git")
        .arg("-C")
        .arg(&ws)
        .args(["init", "-q"])
        .status()?
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&ws)
        .args([
            "-c", "user.email=a@b", "-c", "user.name=a", "commit", "-q",
            "--allow-empty", "-m", "init",
        ])
        .status()?
        .success());
    let base = spawn_provider()?;

    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "agent-run", "--session", "s1", "--dir",
            sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
            "--steps", "1", "--provider",
        ])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .env("JITA_PROVIDER_BASE_URL", &base)
        .env("JITA_PROVIDER_MODEL", "mock-model")
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 1, "codemode 应被真实执行：{report}");
    assert!(
        ws.join(".jita/worktrees/via-e2e").exists(),
        "命名空间子工具 worktree_create 的副作用应经 codemode 真实落在工作区"
    );

    // 会话日志链完整：1 条意图 + 1 条完成记录；完成记录里含 codemode 的
    // results（证明计划里的子工具真的执行了，不是空转）。
    let replay = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["dev", "replay", "--session", "s1", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let v: Value = serde_json::from_slice(&replay.stdout)?;
    assert_eq!(v["chain_valid"], true);
    assert_eq!(v["intents"].as_object().unwrap().len(), 1);
    assert_eq!(v["results"].as_object().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
