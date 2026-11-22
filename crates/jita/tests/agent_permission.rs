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
    spawn_tool_provider(
        "write_file",
        json!({"path": path, "content": "perm write ok\n"}),
    )
}

/// 返回指定工具名与参数的 OpenAI-compatible mock。
fn spawn_tool_provider(name: &str, arguments: Value) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let name = name.to_owned();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if read_body(&mut stream).is_err() {
                continue;
            }
            let arguments = serde_json::to_string(&arguments).unwrap();
            let body = json!({
                "id": "chatcmpl-0", "object": "chat.completion", "created": 0,
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant", "content": Value::Null,
                        "tool_calls": [{
                            "id": "call-0", "type": "function",
                            "function": {"name": name, "arguments": arguments},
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

    // unattended：旧 allow 不再是全局放行开关；ask 一律 needs_human。
    let v = cli_at(
        &[
            "agent", "permission", "check", "--action", "read", "--resource", ".env",
            "--unattended", "allow",
        ],
        &project,
        &home,
    )?;
    assert!(
        v["unattended_decision"].as_str().unwrap().contains("NeedsHuman"),
        "无人值守时 ask 必须返回 NeedsHuman：{v}"
    );
    let v = cli_at(
        &[
            "agent", "permission", "check", "--action", "read", "--resource", ".env",
            "--unattended", "deny",
        ],
        &project,
        &home,
    )?;
    assert!(
        v["unattended_decision"].as_str().unwrap().contains("NeedsHuman"),
        "无人值守时 ask 必须返回 NeedsHuman：{v}"
    );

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

/// Unattended：external_directory 默认 ask 会挂住等待批准；无人值守时
/// 旧 `allow`/`deny` 都不再放行，一律返回 needs_human 且不执行。
/// 只有用户持久化的 `always` allow 规则照常放行。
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

    // unattended=allow 不再是全局放行：不执行，返回 needs_human
    let r = run("s2", Some("allow"))?;
    assert_eq!(r["tool_calls"], 0, "无人值守 allow 不得放行工具：{r}");
    assert!(!outside.exists(), "ask 未批准前不得写外部文件");
    let tui = Command::new(bin())
        .args(["dev", "tui", "--session", "s2", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let tl = String::from_utf8_lossy(&tui.stdout).to_string();
    assert!(tl.contains("needs_human"), "应写结构化 needs_human：{tl}");
    assert!(!tl.contains("\"permission\":"), "无人值守不应挂起权限询问：{tl}");

    // unattended=deny 同样不挂住，返回 needs_human
    let r = run("s3", Some("deny"))?;
    assert_eq!(r["tool_calls"], 0, "deny 应拒绝：{r}");
    let tui = Command::new(bin())
        .args(["dev", "tui", "--session", "s3", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let tl = String::from_utf8_lossy(&tui.stdout).to_string();
    assert!(tl.contains("needs_human"), "应写结构化 needs_human：{tl}");
    assert!(!tl.contains("\"permission\":"), "不应留待批准请求挂住：{tl}");

    // 用户已持久化 always allow → 无人值守也照常放行并真实写入
    cli_at(
        &[
            "agent",
            "permission",
            "allow",
            "external_directory",
            outside_dir.to_str().unwrap(),
        ],
        &ws,
        &home,
    )?;
    let r = run("s4", Some("allow"))?;
    assert_eq!(r["tool_calls"], 1, "always allow 应放行：{r}");
    assert_eq!(std::fs::read_to_string(&outside)?, "perm write ok\n");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// 无人值守时外部副作用属于「必须由人批准」：默认 needs_human、不产生远端
/// 副作用；用户曾 `always` 批准 external_push 后照常放行。
#[test]
fn unattended_external_side_effect_needs_human_unless_saved_always() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    let base = spawn_tool_provider(
        "external_push",
        json!({
            "command": "git push origin main",
            "idempotency_key": "push:unattended:main",
        }),
    )?;

    let run = |session: &str| -> Result<Value> {
        let out = Command::new(bin())
            .args([
                "dev", "agent-run", "--session", session, "--dir",
                sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
                "--steps", "1", "--provider",
            ])
            .env("HOME", &home)
            .env("JITA_AGENT", "build")
            .env("JITA_PERMISSION_UNATTENDED", "allow")
            .env("JITA_PROVIDER_BASE_URL", &base)
            .env("JITA_PROVIDER_MODEL", "mock-model")
            .output()?;
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        Ok(serde_json::from_slice(&out.stdout)?)
    };

    // 未持久批准：返回 needs_human，不执行、不写完成记录。
    let r = run("push-1")?;
    assert_eq!(r["tool_calls"], 0, "外部副作用应暂停：{r}");
    let remote = sessions.join("remote.log");
    assert!(!remote.exists(), "不得产生远端副作用");
    let tui = Command::new(bin())
        .args(["dev", "tui", "--session", "push-1", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let tl = String::from_utf8_lossy(&tui.stdout).to_string();
    assert!(tl.contains("needs_human"), "应写结构化 needs_human：{tl}");
    assert!(tl.contains("external_push"), "原因应指向外部副作用：{tl}");

    // 用户 always 批准 external_push → 放行并真实产生一次远端副作用。
    cli_at(
        &["agent", "permission", "allow", "external_push", "*"],
        &ws,
        &home,
    )?;
    let r = run("push-2")?;
    assert_eq!(r["tool_calls"], 1, "always allow 后应执行：{r}");
    let text = std::fs::read_to_string(&remote)?;
    assert_eq!(
        text.lines()
            .filter(|l| l.contains("push:unattended:main"))
            .count(),
        1,
        "同一幂等键只执行一次：{text}"
    );

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
