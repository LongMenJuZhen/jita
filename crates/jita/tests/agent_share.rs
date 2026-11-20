//! 文档 15 阶段 M：三个「纯本地待补」能力的端到端验收。
//!
//! 对照 docs/15 第 5 节此前把 `tool_output` / `share` 等归为「需外部服务/架构不同」——
//! 子代理对照 opencode 源码核实它们其实是**纯本地消费实现**。阶段 M 接线：
//! - `tool_output`：大输出截断时把完整输出落盘到 `tool-output/`，返回 `output_path`；
//! - `share`：`jita agent share` 把会话日志导出成本地 HTML/JSON（不上传云端）；
//! - 命令模板：`$1..$N` 最后一个吞并剩余参数、无占位符自动追加 input（单测见 command.rs）。

use anyhow::Result;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-share-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn cli(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "命令 {:?} 失败：{}\nstdout={}",
        args,
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!("命令 {:?} 输出不是 JSON：{}", args, String::from_utf8_lossy(&out.stdout))
    })
}

/// 用一个脚本会话（dev agent-run，无需模型）产生真实 hlog，再导出 HTML/JSON。
fn seed_session(root: &PathBuf, session: &str) -> (String, String) {
    let dir = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "agent-run", "--session", session, "--dir",
            dir.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
            "--steps", "1",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(report["tool_calls"].as_u64().unwrap() >= 1, "应产生工具调用：{report}");
    (dir.to_str().unwrap().to_owned(), ws.to_str().unwrap().to_owned())
}

#[test]
fn share_exports_local_html_and_json_with_chain_intact() -> Result<()> {
    let root = tmp();
    let (dir, _ws) = seed_session(&root, "s1");

    // HTML 导出：自包含、含记录、明确标注不上传云端
    let html = cli(&["agent", "share", "--session", "s1", "--dir", &dir, "--format", "html"]);
    assert_eq!(html["chain_valid"], true);
    assert!(html["records"].as_u64().unwrap() >= 3, "记录数：{html}");
    assert!(html["note"].as_str().unwrap().contains("不上传云端"));
    let html_path = html["path"].as_str().unwrap();
    let html_text = std::fs::read_to_string(html_path)?;
    assert!(html_text.contains("<!doctype html>"));
    assert!(html_text.contains("jita · 会话 s1"));
    assert!(html_text.contains("<tbody>"), "应含记录表格：{html_text}");
    assert!(html_text.contains("日志即真相"));

    // JSON 导出：结构化记录可解析、链完整、note 诚实
    let json_out = cli(&["agent", "share", "--session", "s1", "--dir", &dir, "--format", "json"]);
    assert_eq!(json_out["chain_valid"], true);
    let json_path = json_out["path"].as_str().unwrap();
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(json_path)?)?;
    assert_eq!(doc["chain_valid"], true);
    assert!(doc["records"].as_array().unwrap().len() >= 3);
    assert!(doc["records"][0].get("seq").is_some(), "记录应含 seq");
    assert!(doc["records"][0].get("payload").is_some(), "记录应含 payload");
    assert!(doc["note"].as_str().unwrap().contains("不上传云端"));

    // --out 指定路径 + 非法 format 明确报错
    let custom = root.join("custom").join("report.json");
    let c = cli(&[
        "agent", "share", "--session", "s1", "--dir", &dir,
        "--format", "json", "--out", custom.to_str().unwrap(),
    ]);
    assert_eq!(c["path"].as_str().unwrap(), custom.to_str().unwrap());
    assert!(custom.exists(), "--out 应真实写文件");
    let bad = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["agent", "share", "--session", "s1", "--dir", &dir, "--format", "pdf"])
        .output()?;
    assert!(!bad.status.success(), "非法 format 应明确失败");
    assert!(String::from_utf8_lossy(&bad.stderr).contains("html 或 json"));

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// `config.tool_output.max_bytes` 驱动截断阈值：大输出被截断并落盘、可回读。
#[test]
fn tool_output_config_drives_truncation_and_persists_full_output() -> Result<()> {
    // 通过 codemode 编排一个会产生大输出的工具（codemode 契约目录很长），
    // 并设一个很小的 output_limit，验证 Registry::execute 的落盘路径。
    // 这里直接在库层之外观察：用 `jita agent tools` 无法触发截断，故用
    // 一个 provider mock 让 shell 工具输出超长文本，配合 config.toml 的 max_bytes。
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(ws.join(".jita"))?;
    // config.toml：极小的 max_bytes 让 shell 输出必然截断
    std::fs::write(
        ws.join(".jita").join("config.toml"),
        "[tool_output]\nmax_bytes = 40\n",
    )?;

    // 用 provider mock 让模型调用 shell 打印超长文本
    let base = spawn_long_output_provider()?;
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
    assert_eq!(report["tool_calls"], 1, "shell 工具应执行：{report}");

    // 完成记录里的 result 应含 output_path（模型可见）
    let tui = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["dev", "tui", "--session", "s1", "--dir", sessions.to_str().unwrap()])
        .output()?;
    let tl = String::from_utf8_lossy(&tui.stdout).to_string();
    assert!(tl.contains("output_path"), "完成记录应含 output_path：{tl}");
    assert!(tl.contains("tool-output"), "完成记录应指向落盘目录：{tl}");

    // 落盘文件真实存在、且是完整（未截断）输出：config max_bytes=40 让 300 字符
    // 输出必然截断；若 config 没生效（默认 50000）就不会有落盘文件。
    let tool_output_dir = sessions.join("tool-output");
    let files: Vec<PathBuf> = std::fs::read_dir(&tool_output_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("txt"))
        .collect();
    assert!(
        !files.is_empty(),
        "config 驱动截断后应落盘：{tool_output_dir:?}"
    );
    let full = std::fs::read_to_string(&files[0])?;
    assert!(full.len() >= 300, "落盘应保留完整输出（>=300 字符）：len={}", full.len());
    assert!(full.contains("AAAAAAAAAA"), "落盘内容应为完整 shell 输出");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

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
    let len = head.lines().find_map(|l| {
        l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())
    }).unwrap_or(0);
    while buf.len() < hdr + len {
        let n = stream.read(&mut chunk)?;
        if n == 0 { break; }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(())
}

/// 返回一个 shell 工具调用，命令打印 200 个字符（超过 config 的 40 上限）。
fn spawn_long_output_provider() -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if read_body(&mut stream).is_err() { continue; }
            let args = serde_json::to_string(&json!({
                "command": format!("echo {}", "A".repeat(300)),
            })).unwrap();
            let body = json!({
                "id": "chatcmpl-0", "object": "chat.completion", "created": 0,
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant", "content": Value::Null,
                        "tool_calls": [{
                            "id": "call-0", "type": "function",
                            "function": {"name": "shell", "arguments": args},
                        }],
                    },
                    "finish_reason": "tool_calls",
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            });
            let text = serde_json::to_string(&body).unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                text.len(), text
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    Ok(format!("http://{addr}"))
}
