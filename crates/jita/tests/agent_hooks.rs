//! 文档 15 阶段 O：hooks「15 事件运行时触发」的端到端验收。
//!
//! 核对发现此前对照表虚标：`PermissionReplied` / `SessionIdle` /
//! `TitleGenerated` / `SummaryGenerated` 只存在于 `HookEvent` 枚举与单测，
//! 运行时从不 fire。阶段 O 在真实动作发生时 fire 对应事件并让反馈可见：
//! - `run_gdk` 会话循环结束 → `SessionIdle`（`GdkReport.hook_events` 可见）；
//! - `jita agent title/summary/compact` → `TitleGenerated`/`SummaryGenerated`/
//!   `Compacted`（命令输出 `hook_events`/`hook_domain`/`hook_feedback`）；
//! - `jita agent permission reply` → `PermissionReplied`。
//!
//! 零回归：默认不写额外日志（M0–M5 的 final_seq 不变）；`JITA_AGENT_HOOKS=1`
//! 时 `SessionIdle` 反馈作为 ClientInstruction 落盘，tui/GUI 可见。

use anyhow::Result;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-hooks-e2e-{}-{}",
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

/// OpenAI-compatible mock：返回写工作区外绝对路径的调用（触发 external_directory ask）。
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
                "id": "chatcmpl-0", "object": "chat.completion", "created": 0,
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant", "content": Value::Null,
                        "tool_calls": [{
                            "id": "call-0", "type": "function",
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

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

/// 跑一个脚本会话（无需模型），返回 (sessions 目录, report)。
fn seed_script_session(root: &PathBuf, session: &str) -> Result<(String, Value)> {
    let dir = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;
    let out = Command::new(bin())
        .args([
            "dev", "agent-run", "--session", session, "--dir", dir.to_str().unwrap(),
            "--workspace", ws.to_str().unwrap(), "--steps", "1",
        ])
        .env("HOME", root.join("home"))
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    Ok((dir.to_str().unwrap().to_owned(), serde_json::from_slice(&out.stdout)?))
}

fn cli_json(args: &[&str], home: &std::path::Path) -> Result<Value> {
    let out = Command::new(bin())
        .args(args)
        .env("HOME", home)
        .output()?;
    assert!(
        out.status.success(),
        "命令 {:?} 失败：{}\nstdout={}",
        args,
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// SessionIdle 在 run_gdk 结束时 fire，并出现在 dev agent-run 的 hook_events。
#[test]
fn session_idle_fires_at_end_of_gdk_loop() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    std::fs::create_dir_all(&home)?;
    let (_dir, report) = seed_script_session(&root, "s1")?;
    let events = report["hook_events"]
        .as_array()
        .expect("dev agent-run 应输出 hook_events");
    let joined = events.iter().map(|v| v.as_str().unwrap_or("")).collect::<Vec<_>>().join("\n");
    assert!(joined.contains("SessionIdle"), "会话结束应 fire SessionIdle：{joined}");
    // 会话确实正常跑完（工具调用与链完整）
    assert_eq!(report["tool_calls"], 1, "脚本会话应正常执行：{report}");
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// title / summary / compact 三个 CLI 动作 fire 对应 hook，反馈在命令输出可见。
#[test]
fn title_summary_compact_cli_fire_lifecycle_hooks() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    std::fs::create_dir_all(&home)?;
    let (dir, _report) = seed_script_session(&root, "s1")?;

    for (sub, needle) in [
        ("title", "TitleGenerated"),
        ("summary", "SummaryGenerated"),
        ("compact", "Compacted"),
    ] {
        let out = cli_json(
            &["agent", sub, "--session", "s1", "--dir", &dir],
            &home,
        )?;
        let events = out["hook_events"].as_array().unwrap_or_else(|| panic!("{sub} 缺 hook_events：{out}"));
        let joined = events.iter().map(|v| v.as_str().unwrap_or("")).collect::<Vec<_>>().join("\n");
        assert!(joined.contains(needle), "{sub} 应 fire {needle}：{joined}");
        assert_eq!(out["hook_domain"], "session", "{sub} 事件应属 session 域：{out}");
        let fb = out["hook_feedback"].as_array().unwrap();
        assert!(!fb.is_empty(), "{sub} 应有可见反馈：{out}");
    }
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// permission reply 触发 PermissionReplied（permission 域），反馈可见。
#[test]
fn permission_reply_fires_permission_replied_hook() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    let outside_dir = root.join("outside");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    std::fs::create_dir_all(&outside_dir)?;
    let outside = outside_dir.join("secret.txt");
    let base = spawn_provider(outside.to_str().unwrap())?;

    // 越界写入默认 external_directory ask → 日志里产生一条待批准 permission 记录
    let out = Command::new(bin())
        .args([
            "dev", "agent-run", "--session", "s2", "--dir", sessions.to_str().unwrap(),
            "--workspace", ws.to_str().unwrap(), "--steps", "1", "--provider",
        ])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .env("JITA_PROVIDER_BASE_URL", &base)
        .env("JITA_PROVIDER_MODEL", "mock-model")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 0, "越界写入应被权限拦下：{report}");

    // 从 permission list 拿到待批准请求 id
    let list = cli_json(
        &["agent", "permission", "list", "--session", "s2", "--dir", sessions.to_str().unwrap()],
        &home,
    )?;
    let id = list["pending"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("应有待批准请求：{list}"))
        .to_owned();

    // reply once → 触发 PermissionReplied
    let out = cli_json(
        &["agent", "permission", "reply", &id, "--session", "s2", "--dir", sessions.to_str().unwrap()],
        &home,
    )?;
    let events = out["hook_events"].as_array().unwrap();
    let joined = events.iter().map(|v| v.as_str().unwrap_or("")).collect::<Vec<_>>().join("\n");
    assert!(joined.contains("PermissionReplied"), "reply 应 fire PermissionReplied：{joined}");
    assert_eq!(out["hook_domain"], "permission", "应属 permission 域：{out}");
    assert!(out["hook_feedback"].as_array().unwrap().len() > 0, "应有可见反馈：{out}");
    assert!(joined.contains("external_directory"), "事件应带权限动作：{joined}");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// JITA_AGENT_HOOKS=1 时 SessionIdle 反馈作为 ClientInstruction 落盘、tui 可见；
/// 默认不写额外记录（M0–M5 final_seq 不变）。
#[test]
fn session_idle_feedback_is_logged_only_when_hooks_enabled() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    std::fs::create_dir_all(&home)?;

    // 默认：hook_events 里有 SessionIdle，但不新增 ClientInstruction 记录
    let (dir_default, rep_default) = seed_script_session(&root, "s1")?;
    let tui_default = Command::new(bin())
        .args(["dev", "tui", "--session", "s1", "--dir", &dir_default])
        .env("HOME", &home)
        .output()?;
    let tl_default = String::from_utf8_lossy(&tui_default.stdout).to_string();
    assert!(!tl_default.contains("session.idle"), "默认不应把 SessionIdle 落盘：{tl_default}");
    let ev_default = rep_default["hook_events"].as_array().unwrap().iter()
        .map(|v| v.as_str().unwrap_or("")).collect::<Vec<_>>().join("\n");
    assert!(ev_default.contains("SessionIdle"));

    // hooks 开启：SessionIdle 反馈落盘，tui 可见
    let dir = root.join("sessions2");
    let ws = root.join("ws2");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;
    let out = Command::new(bin())
        .args([
            "dev", "agent-run", "--session", "s2", "--dir", dir.to_str().unwrap(),
            "--workspace", ws.to_str().unwrap(), "--steps", "1",
        ])
        .env("HOME", &home)
        .env("JITA_AGENT_HOOKS", "1")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let tui = Command::new(bin())
        .args(["dev", "tui", "--session", "s2", "--dir", dir.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let tl = String::from_utf8_lossy(&tui.stdout).to_string();
    assert!(tl.contains("session.idle"), "hooks 开启应把 SessionIdle 落盘：{tl}");
    assert!(tl.contains("进入空闲"), "应含 LifecycleHook 反馈：{tl}");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
