//! 文档 15 阶段 P：权限细则（对齐 opencode `core/permission.ts`）的端到端验收。
//!
//! - `allows` / `assertNotDenied`（只判定不询问）、结构化 `Blocked`（rules/reason）；
//! - 多资源求值（对齐 `evaluateInput` 全资源取最严，此前 `ask` 只看第一个）；
//! - `Unattended` 无人值守（ask 不挂住）、`ignoresCase`（库层单测）；
//! - GDK 拒绝日志带结构化 Blocked，替补后能重放「为什么没执行」。

use anyhow::Result;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-perm-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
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

/// OpenAI-compatible mock：返回一个 `write_file` 调用（path 由调用方给定）。
fn spawn_provider(path: &str) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let path = path.to_owned();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if read_body(&mut stream).is_err() {
                continue;
            }
            let arguments = serde_json::to_string(&json!({
                "path": path,
                "content": "perm write ok\n",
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

fn write_config(project: &PathBuf, body: &str) -> Result<()> {
    let dir = project.join(".jita");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("config.toml"), body)?;
    Ok(())
}

fn cli_at(args: &[&str], cwd: &PathBuf, home: &std::path::Path) -> Result<Value> {
    let out = Command::new(bin())
        .args(args)
        .current_dir(cwd)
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

/// permission check：effects（多资源）/ allows / assert_not_denied / blocked / unattended。
#[test]
fn permission_check_reports_effects_allows_and_unattended() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let project = root.join("proj");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    // 全局 deny 规则（对齐运行时 config.permissions 叠加）
    write_config(
        &project,
        "permissions = [{ action = \"edit\", resource = \"*.rs\", effect = \"deny\" }]\n",
    )?;

    // .env 默认 ask：allows=false、assert_not_denied 通过（ask 不询问）
    let v = cli_at(
        &["agent", "permission", "check", "--action", "read", "--resource", ".env"],
        &project,
        &home,
    )?;
    assert_eq!(v["effects"], json!(["ask"]));
    assert_eq!(v["allows"], false);
    assert_eq!(v["assert_not_denied_ok"], true);

    // 多资源：各自求值（read 的 .env 系列 + 普通文件）
    let v = cli_at(
        &[
            "agent", "permission", "check", "--action", "read", "--resource", "a.rs",
            "--more", "prod.env", "--more", "b.rs",
        ],
        &project,
        &home,
    )?;
    assert_eq!(v["effects"], json!(["allow", "ask", "allow"]));
    assert_eq!(v["resources"].as_array().unwrap().len(), 3);

    // 命中 deny：结构化 Blocked（rules 含 deny 规则 + reason）
    let v = cli_at(
        &["agent", "permission", "check", "--action", "edit", "--resource", "x.rs"],
        &project,
        &home,
    )?;
    assert_eq!(v["allows"], false);
    assert_eq!(v["assert_not_denied_ok"], false);
    let blocked = &v["blocked"];
    assert_eq!(blocked["action"], "edit");
    assert!(blocked["rules"].as_array().unwrap().iter().any(|r| r["effect"] == "deny"));
    assert!(blocked["reason"].as_str().unwrap().contains("denied"));

    // unattended：allow 放行 / deny 无人可批准→拒绝
    let v = cli_at(
        &[
            "agent", "permission", "check", "--action", "read", "--resource", ".env",
            "--unattended", "allow",
        ],
        &project,
        &home,
    )?;
    assert_eq!(v["unattended_decision"], "Allow");
    let v = cli_at(
        &[
            "agent", "permission", "check", "--action", "read", "--resource", ".env",
            "--unattended", "deny",
        ],
        &project,
        &home,
    )?;
    assert_eq!(v["unattended_decision"], "Deny");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// GDK Deny：会话日志的 permission_denied 带结构化 Blocked（rules/reason）。
#[test]
fn gdk_deny_logs_structured_blocked_rules() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    // 全局 deny write（write_file 的 action = write）
    write_config(
        &ws,
        "permissions = [{ action = \"write\", resource = \"*\", effect = \"deny\" }]\n",
    )?;
    let base = spawn_provider("a.txt")?;
    let out = Command::new(bin())
        .args([
            "dev", "agent-run", "--session", "s1", "--dir", sessions.to_str().unwrap(),
            "--workspace", ws.to_str().unwrap(), "--steps", "1", "--provider",
        ])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .env("JITA_PROVIDER_BASE_URL", &base)
        .env("JITA_PROVIDER_MODEL", "mock-model")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 0, "deny 应拦下工具：{report}");

    let tui = Command::new(bin())
        .args(["dev", "tui", "--session", "s1", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let tl = String::from_utf8_lossy(&tui.stdout).to_string();
    assert!(tl.contains("permission_denied"), "应记录拒绝：{tl}");
    assert!(tl.contains("\"rules\""), "拒绝日志应带结构化 rules：{tl}");
    assert!(tl.contains("Permission denied"), "拒绝日志应带 reason：{tl}");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// Unattended：external_directory 默认 ask 会挂住等待批准；
/// JITA_PERMISSION_UNATTENDED=allow 放行（工具执行、外部文件写入），
/// =deny 无人可批准→拒绝（不挂住）。
#[test]
fn unattended_settles_external_directory_ask() -> Result<()> {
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

    let run = |session: &str, unattended: Option<&str>| -> Result<Value> {
        let mut c = Command::new(bin());
        c.args([
            "dev", "agent-run", "--session", session, "--dir", sessions.to_str().unwrap(),
            "--workspace", ws.to_str().unwrap(), "--steps", "1", "--provider",
        ])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .env("JITA_PROVIDER_BASE_URL", &base)
        .env("JITA_PROVIDER_MODEL", "mock-model");
        if let Some(u) = unattended {
            c.env("JITA_PERMISSION_UNATTENDED", u);
        }
        let out = c.output()?;
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        Ok(serde_json::from_slice(&out.stdout)?)
    };

    // 默认：ask 挂住，工具不执行，外部文件不存在
    let r = run("s1", None)?;
    assert_eq!(r["tool_calls"], 0, "默认应等待批准：{r}");
    assert!(!outside.exists());

    // unattended=allow：放行，工具执行、外部文件真实写入
    let r = run("s2", Some("allow"))?;
    assert_eq!(r["tool_calls"], 1, "allow 应放行工具：{r}");
    assert_eq!(std::fs::read_to_string(&outside)?, "perm write ok\n");

    // unattended=deny：无人可批准→拒绝，不挂住（无待批准请求）
    let r = run("s3", Some("deny"))?;
    assert_eq!(r["tool_calls"], 0, "deny 应拒绝：{r}");
    let tui = Command::new(bin())
        .args(["dev", "tui", "--session", "s3", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let tl = String::from_utf8_lossy(&tui.stdout).to_string();
    assert!(tl.contains("permission_denied"), "deny 应写拒绝记录而非 permission 询问：{tl}");
    assert!(!tl.contains("\"permission\":"), "不应留待批准请求挂住：{tl}");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
