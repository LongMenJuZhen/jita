//! M0 新门槛（docs/07）：「接本地小模型时能跑通一个简单任务」。
//!
//! 用宿主本地 Ollama（OpenAI 兼容端点）+ qwen3.5:0.8b 真实模型，经
//! goose-providers 的 `OpenAiProvider` 发起请求，模型返回的 tool_calls 由
//! GDK 的 `ToolOperation` 执行，结果写进会话日志与工作区。
//!
//! 没有本地 Ollama / 没有支持 tools 的模型时明确跳过（不算失败），保证 CI 可跑。

use anyhow::{Context, Result};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-local-llm-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// 找一个本地可用的、支持 tools 的小模型（优先 qwen3.5 / qwen3 系列）。
fn local_tool_model() -> Result<Option<String>> {
    let out = Command::new("curl")
        .args([
            "-sf",
            "--max-time",
            "3",
            "http://127.0.0.1:11434/api/tags",
        ])
        .output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let tags: Value = serde_json::from_slice(&out.stdout)?;
    let models = tags
        .get("models")
        .and_then(Value::as_array)
        .context("tags 缺少 models")?;
    for want in ["qwen3.5", "qwen3", "qwen2.5:1.5b", "qwen2.5:0.5b"] {
        if let Some(m) = models.iter().find(|m| {
            m.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.starts_with(want))
                && m.get("capabilities")
                    .and_then(Value::as_array)
                    .is_some_and(|c| c.iter().any(|x| x.as_str() == Some("tools")))
        }) {
            return Ok(Some(
                m.get("name")
                    .and_then(Value::as_str)
                    .unwrap()
                    .to_owned(),
            ));
        }
    }
    Ok(None)
}

#[test]
fn m0_local_small_model_drives_a_real_tool_call() -> Result<()> {
    let model = match local_tool_model()? {
        Some(m) => m,
        None => {
            eprintln!("skip: 本地没有可用的 Ollama tools 模型");
            return Ok(());
        }
    };

    let root = tmp();

    // 真实小模型偶发不产生 tool_call（或与 provider_config 测试并行抢
    // Ollama），换新会话重试一次；每轮全新目录，不受恢复逻辑影响。
    let mut dir_s = String::new();
    let mut ws_s = String::new();
    let mut session = String::new();
    let mut ok = false;
    let mut last_detail = String::new();
    for attempt in 0..2 {
        let dir = root.join(format!("sessions-{attempt}"));
        let ws = root.join(format!("ws-{attempt}"));
        std::fs::create_dir_all(&dir)?;
        std::fs::create_dir_all(&ws)?;
        dir_s = dir.to_str().unwrap().to_owned();
        ws_s = ws.to_str().unwrap().to_owned();
        session = format!("p{attempt}");

        let out = Command::new(bin())
            .args([
                "dev", "agent-run",
                "--session",
                &session,
                "--dir",
                &dir_s,
                "--workspace",
                &ws_s,
                "--steps",
                "1",
                "--provider",
            ])
            .env("JITA_PROVIDER_BASE_URL", "http://127.0.0.1:11434")
            .env("JITA_PROVIDER_MODEL", &model)
            .env(
                "JITA_PROVIDER_SYSTEM",
                "You MUST call the write_file tool with a relative filename like a.txt and content hello. Never use absolute paths. Never reply with plain text.",
            )
            .env(
                "JITA_PROVIDER_PROMPT",
                "Write the text hello into a.txt using the write_file tool.",
            )
            .output()?;
        if !out.status.success() {
            last_detail = format!("进程失败: {}", String::from_utf8_lossy(&out.stderr));
            continue;
        }
        let report: Value = serde_json::from_slice(&out.stdout)?;
        let a_txt = ws.join("a.txt");
        // 小模型偶发给内容加尾随换行（"hello\n"）；测试意图是「模型给出的参数
        // 真实写进工作区」，trim 后比较即可，仍要求 tool_call 真实执行 + 文件真实写入。
        let file_ok = a_txt.exists()
            && std::fs::read_to_string(&a_txt)?.trim() == "hello";
        if report["tool_calls"].as_u64().unwrap_or(0) >= 1 && file_ok {
            ok = true;
            break;
        }
        last_detail = format!("报告={report}，a.txt={file_ok}");
    }
    assert!(ok, "真实模型应完成工具调用（重试后仍失败）：{last_detail}");

    // 会话日志：1 条意图 + 1 条完成记录，且 epoch 来自单机本地仲裁
    let replay = Command::new(bin())
        .args(["dev", "replay", "--session", &session, "--dir", &dir_s])
        .output()?;
    let v: Value = serde_json::from_slice(&replay.stdout)?;
    assert_eq!(v["chain_valid"], true);
    assert_eq!(v["intents"].as_object().unwrap().len(), 1);
    assert_eq!(v["results"].as_object().unwrap().len(), 1);
    assert!(v["epoch"].as_u64().unwrap() >= 1);

    // 模型给出的参数写进了工作区（不是脚本预设）；容忍小模型偶发的尾随换行
    let written = std::fs::read_to_string(std::path::Path::new(&ws_s).join("a.txt"))?;
    assert_eq!(
        written.trim(),
        "hello",
        "工具应写入模型给出的内容，实际：{written:?}"
    );

    // 时间线保留模型返回的原始 toolRequest
    let tui = Command::new(bin())
        .args(["dev", "tui", "--session", &session, "--dir", &dir_s])
        .output()?;
    assert!(String::from_utf8_lossy(&tui.stdout).contains("toolRequest"));

    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "M0 本地小模型验收通过：{} 真实 OpenAI-compatible 调用产生 tool_call，\
         GDK 执行写文件并写入会话日志（epoch 来自单机本地仲裁）",
        model
    );
    Ok(())
}
