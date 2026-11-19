//! 客户端「凭据」配置页 → harnessd 的闭环验收（docs/06 / 09）。
//!
//! 用户在原生 UI 里填的模型提供方配置写进本机 provider.toml；harnessd 启动时
//! 读取它，**不需要任何 JITA_PROVIDER_* 环境变量**。凭据只落本机文件，不经
//! Cloudflare（AGENTS.md 硬约束）。

use anyhow::Result;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-provider-config-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// 用客户端的 `SettingsState::save` 写一份配置，模拟用户在配置页点「保存」。
fn save_ui_config(path: &PathBuf) -> Result<()> {
    let mut s = jita_core::config::SettingsState::default();
    s.apply_ollama_preset(); // 本地 Ollama · qwen3.5:0.8b
    s.save(path)?;
    Ok(())
}

#[test]
fn saved_settings_are_read_by_harnessd() -> Result<()> {
    let root = tmp();
    std::fs::create_dir_all(&root)?;
    let path = root.join("provider.toml");
    save_ui_config(&path)?;

    let cfg = jita_session::provider::ProviderConfig::from_saved(&path)?
        .expect("启用的配置应被 harnessd 读到");
    assert_eq!(cfg.base_url, "http://127.0.0.1:11434");
    assert_eq!(cfg.model, "qwen3.5:0.8b");
    assert!(cfg.api_key.is_empty(), "本地 Ollama 不需要 API key");
    assert!(!cfg.system_prompt.is_empty());

    // 关闭状态 / 路径不存在都回退到脚本推理
    let mut disabled = jita_core::config::SettingsState::default();
    disabled.settings.enabled = false;
    disabled.settings.base_url = "https://api.example.com".into();
    disabled.settings.model = "gpt-4o-mini".into();
    disabled.save(&root.join("disabled.toml"))?;
    assert!(jita_session::provider::ProviderConfig::from_saved(&root.join("disabled.toml"))?.is_none());
    assert!(jita_session::provider::ProviderConfig::from_saved(&root.join("nope.toml"))?.is_none());

    let _ = std::fs::remove_dir_all(&root);
    eprintln!("配置闭环（读取）通过：UI 保存的 provider.toml 被 harnessd 解析，禁用/缺失时回退脚本推理");
    Ok(())
}

#[test]
fn saved_ui_config_drives_real_provider_without_env_vars() -> Result<()> {
    // 需要本地 Ollama + qwen3.5:0.8b；没有则跳过（CI 无模型时不算失败）
    let tags = Command::new("curl")
        .args([
            "-sf",
            "--max-time",
            "3",
            "http://127.0.0.1:11434/api/tags",
        ])
        .output();
    let has_model = tags
        .map(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout).contains("qwen3.5:0.8b")
        })
        .unwrap_or(false);
    if !has_model {
        eprintln!("skip: 本地没有 Ollama qwen3.5:0.8b");
        return Ok(());
    }

    let root = tmp();
    let config = root.join("provider.toml");
    save_ui_config(&config)?;

    // 关键：不设任何 JITA_PROVIDER_* 环境变量，只给 JITA_PROVIDER_CONFIG。
    // 真实小模型偶发不产生 tool_call（或与 local_llm 测试并行抢 Ollama），
    // 换新会话重试一次；每轮都是全新目录，不受恢复逻辑影响。
    let mut passed = false;
    let mut last_detail = String::new();
    for attempt in 0..2 {
        let dir = root.join(format!("sessions-{attempt}"));
        let ws = root.join(format!("ws-{attempt}"));
        std::fs::create_dir_all(&dir)?;
        std::fs::create_dir_all(&ws)?;
        let session = format!("p{attempt}");

        let mut cmd = Command::new(bin());
        cmd.args([
            "dev", "agent-run",
            "--session",
            &session,
            "--dir",
            dir.to_str().unwrap(),
            "--workspace",
            ws.to_str().unwrap(),
            "--steps",
            "1",
            "--provider",
        ]);
        for key in [
            "JITA_PROVIDER_BASE_URL",
            "JITA_PROVIDER_API_KEY",
            "JITA_PROVIDER_MODEL",
            "JITA_PROVIDER_SYSTEM",
            "JITA_PROVIDER_PROMPT",
        ] {
            cmd.env_remove(key);
        }
        let out = cmd.env("JITA_PROVIDER_CONFIG", &config).output()?;
        if !out.status.success() {
            last_detail = format!("进程失败: {}", String::from_utf8_lossy(&out.stderr));
            continue;
        }
        let report: Value = serde_json::from_slice(&out.stdout)?;
        let a_txt = ws.join("a.txt");
        let file_ok = a_txt.exists() && std::fs::read_to_string(&a_txt)? == "hello";
        if report["tool_calls"].as_u64().unwrap_or(0) >= 1 && file_ok {
            passed = true;
            break;
        }
        last_detail = format!("报告={report}，a.txt={file_ok}");
    }
    assert!(
        passed,
        "仅凭 UI 保存的配置应让真实模型调用 write_file（重试后仍失败）：{last_detail}"
    );

    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "配置闭环（真实调用）通过：不带任何 JITA_PROVIDER_* 环境变量，\
         仅凭 UI 保存的 provider.toml 让 qwen3.5:0.8b 真实调用 write_file"
    );
    Ok(())
}
