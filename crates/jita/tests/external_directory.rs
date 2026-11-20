//! 文档 15 阶段 K：external_directory 路径权限动作的端到端验收。
//!
//! 对照表声称的 `external_directory` 此前是虚标：`safe_path` 对绝对路径
//! （哪怕 `/etc/passwd`）只要不含 `..` 就放行，`read`/`edit` 会直接读写
//! 工作区外文件。阶段 K 接线后：越界路径改用 `external_directory` 动作
//! 走权限闸门，默认 ask（记录待批准、工具不执行）；用户批准（always 持久化）
//! 后放行，工具能真正访问工作区外路径。

use anyhow::Result;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-ext-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn read_body(stream: &mut TcpStream) -> Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let hdr = loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            anyhow::bail!("连接提前关闭");
        }
        buf.extend_from_slice(&tmp[..n]);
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
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Ok(())
}

/// OpenAI-compatible mock：每次返回一个写工作区外绝对路径的 write_file 调用。
fn spawn_provider(outside: &str) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let outside = outside.to_owned();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if read_body(&mut stream).is_err() {
                continue;
            }
            let arguments = serde_json::to_string(&json!({
                "path": outside,
                "content": "external write ok\n",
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
    Ok(format!("http://{addr}"))
}

fn cli(args: &[&str], home: &std::path::Path) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(args)
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "命令 {:?} 失败：{}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "命令 {:?} 输出不是 JSON：{}",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

/// 默认：越界路径被 external_directory 权限拦下。
#[test]
fn external_directory_is_asked_by_default_and_blocks_the_tool() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    let outside = root.join("outside").join("secret.txt");
    std::fs::create_dir_all(outside.parent().unwrap())?;
    let base = spawn_provider(outside.to_str().unwrap())?;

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
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout)?;
    // 权限拦下后不产生 ToolIntent/ToolResult，工具未执行，外部文件不存在。
    assert_eq!(report["tool_calls"], 0, "越界写入应被拦截：{report}");
    assert!(!outside.exists(), "外部文件不应被写入");
    // 日志里应留下 external_directory 的待批准记录。
    let tui = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["dev", "tui", "--session", "s1", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let tl = String::from_utf8_lossy(&tui.stdout).to_string();
    assert!(tl.contains("external_directory"), "应记录 external_directory 权限询问：{tl}");
    let replay = cli(
        &["dev", "replay", "--session", "s1", "--dir", sessions.to_str().unwrap()],
        &home,
    );
    assert_eq!(replay["chain_valid"], true);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// 用户批准（always 持久化）后：external_directory 放行，工具真正写外部文件。
#[test]
fn external_directory_permission_allow_then_rerun_writes_outside_file() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    let outside_dir = root.join("outside");
    std::fs::create_dir_all(&outside_dir)?;
    let outside = outside_dir.join("secret.txt");

    // `jita agent permission allow external_directory <dir>` 落盘规则（与会话同 HOME）。
    let allow = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "agent", "permission", "allow", "external_directory",
            outside_dir.to_str().unwrap(),
        ])
        .env("HOME", &home)
        .output()?;
    assert!(allow.status.success(), "{}", String::from_utf8_lossy(&allow.stderr));

    let base = spawn_provider(outside.to_str().unwrap())?;
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "agent-run", "--session", "s2", "--dir",
            sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
            "--steps", "1", "--provider",
        ])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .env("JITA_PROVIDER_BASE_URL", &base)
        .env("JITA_PROVIDER_MODEL", "mock-model")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 1, "批准后应放行工具：{report}");
    assert_eq!(
        std::fs::read_to_string(&outside)?,
        "external write ok\n",
        "外部文件应真正写入"
    );
    let replay = cli(
        &["dev", "replay", "--session", "s2", "--dir", sessions.to_str().unwrap()],
        &home,
    );
    assert_eq!(replay["chain_valid"], true);
    assert_eq!(replay["intents"].as_object().unwrap().len(), 1);
    assert_eq!(replay["results"].as_object().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
