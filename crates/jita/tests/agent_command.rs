//! 文档 15 阶段 Q：命令系统细则（对齐 opencode `core/config/plugin/command.ts`）的端到端验收。
//!
//! - 命令级 `agent` / `model` 覆盖（switchAgent / switchModel）：从 frontmatter
//!   提取 → 作为运行时 env → provider 用该 model、agent 权限生效；
//! - `{command,commands}` 双目录发现（库层单测见 command.rs）、config.shell、
//!   combineOutput；
//! - `jita agent config` 的 `command_overrides` / `reference_catalog` 可见证据。

use anyhow::Result;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-cmd-e2e-{}-{}",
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

/// 一次读取 HTTP 请求的 header + body，返回解析后的 JSON。
fn read_request(stream: &mut TcpStream) -> Result<Value> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let hdr = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            anyhow::bail!("eof");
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
    Ok(serde_json::from_slice(&buf[hdr..hdr + len])?)
}

/// OpenAI-compatible mock：记录每个请求（含 model），返回一个 write_file 调用。
fn spawn_recording_provider(bodies: Arc<Mutex<Vec<Value>>>) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let req = match read_request(&mut stream) {
                Ok(v) => v,
                Err(_) => continue,
            };
            bodies.lock().unwrap().push(req);
            let arguments = serde_json::to_string(&json!({
                "path": "cmd-out.txt",
                "content": "from command\n",
            }))
            .unwrap();
            let resp = json!({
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

/// 命令级 agent/model 覆盖：frontmatter 提取 → 运行时 env → 生效。
#[test]
fn command_agent_and_model_overrides_take_effect() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    let commands = ws.join("commands");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&commands)?;
    // commands/ 目录下的命令（阶段 Q 新增发现目录），声明 agent=plan、model
    std::fs::write(
        commands.join("deploy.md"),
        "---\ndescription: deploy\nagent: plan\nmodel: cmd-override-model\n---\nDeploy $ARGUMENTS",
    )?;

    // 库层确认命令发现 + 覆盖字段（ws 作为发现根目录，其下 commands/）
    let cmd = {
        let roots = vec![ws.clone()];
        let found = jita_agent::command::discover(&roots)?;
        found
            .into_iter()
            .find(|c| c.name == "deploy")
            .expect("commands/deploy.md 应被发现")
    };
    assert_eq!(cmd.agent.as_deref(), Some("plan"));
    assert_eq!(cmd.model.as_deref(), Some("cmd-override-model"));

    let bodies = Arc::new(Mutex::new(Vec::new()));
    let base = spawn_recording_provider(bodies.clone())?;

    // 把命令级覆盖转成运行时 env（GUI submit 的做法）跑 dev agent-run。
    // 返回 (report, tool 是否真的执行)。
    let run = |session: &str, agent: Option<&str>| -> Result<(Value, bool)> {
        let mut c = Command::new(bin());
        c.args([
            "dev", "agent-run", "--session", session, "--dir", sessions.to_str().unwrap(),
            "--workspace", ws.to_str().unwrap(), "--steps", "1", "--provider",
        ])
        .env("HOME", &home)
        .env("JITA_PROVIDER_BASE_URL", &base)
        .env("JITA_PROVIDER_MODEL", cmd.model.as_deref().unwrap());
        if let Some(a) = agent {
            c.env("JITA_AGENT", a);
        } else {
            c.env("JITA_AGENT", "build");
        }
        let out = c.output()?;
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        Ok((serde_json::from_slice(&out.stdout)?, ws.join("cmd-out.txt").exists()))
    };

    // 命令级 agent=plan：write 被 deny → 工具不执行
    let (report_plan, wrote_plan) = run("s_plan", cmd.agent.as_deref())?;
    assert_eq!(report_plan["tool_calls"], 0, "plan(write deny) 应拦下工具：{report_plan}");
    assert!(!wrote_plan, "plan 覆盖：cmd-out.txt 不应写入");
    let tui = Command::new(bin())
        .args(["dev", "tui", "--session", "s_plan", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let tl = String::from_utf8_lossy(&tui.stdout).to_string();
    assert!(!tl.contains("RESULT"), "plan 覆盖：不应有 ToolResult：{tl}");

    // model 覆盖：provider 收到的请求 model 应是命令指定值
    let got = bodies.lock().unwrap();
    assert!(!got.is_empty(), "应有 provider 请求");
    assert_eq!(
        got[0]["model"].as_str(),
        Some("cmd-override-model"),
        "命令级 model 覆盖应生效：{:?}",
        got[0]
    );
    drop(got);

    // 对照组：同一 mock、换成 build（write allow）→ 工具执行、文件真实写入。
    // 证明上面「工具未执行」确实是 plan 覆盖导致，而非 mock 不工作。
    let (report_build, wrote_build) = run("s_build", Some("build"))?;
    assert_eq!(report_build["tool_calls"], 1, "build 应放行 write：{report_build}");
    assert!(wrote_build, "build 对照：cmd-out.txt 应真实写入");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// `jita agent config` 输出命令覆盖声明 + 命名源 catalog（含 hidden/description）。
#[test]
fn config_reports_command_overrides_and_reference_catalog() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let proj = root.join("proj");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(proj.join(".jita"))?;
    std::fs::write(
        proj.join(".jita/config.toml"),
        r#"
[commands.ship]
template = "Ship $ARGUMENTS"
agent = "plan"
model = "qwen3.5:0.8b"

[references.docs]
path = "~/docs"
description = "项目文档"

[references.internal]
path = "vendor/x"
hidden = true
"#,
    )?;
    let out = Command::new(bin())
        .args(["agent", "config"])
        .current_dir(&proj)
        .env("HOME", &home)
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let d: Value = serde_json::from_slice(&out.stdout)?;

    let ov = &d["command_overrides"];
    assert!(
        ov.as_array().unwrap().iter().any(|c| {
            c["name"] == "ship" && c["agent"] == "plan" && c["model"] == "qwen3.5:0.8b"
        }),
        "命令覆盖声明应可见：{ov}"
    );
    let cat = &d["reference_catalog"];
    assert!(
        cat.as_array().unwrap().iter().any(|r| {
            r["name"] == "docs" && r["description"] == "项目文档" && r["hidden"] == false
        }),
        "命名源 catalog 应含描述：{cat}"
    );
    assert!(
        cat.as_array().unwrap().iter().any(|r| r["name"] == "internal" && r["hidden"] == true),
        "hidden 源应在 catalog 标注：{cat}"
    );

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
