//! 文档 15 阶段 J：instructions 发现的 CLI 端到端验收。
//! 对齐 opencode `core/instruction-discovery.ts` 的 `preferAgents` /
//! `filenames` / 全局 `~/.claude/CLAUDE.md` 回退语义。
//! 用独立 HOME + 独立 project 目录，避免真实环境文件干扰。

use anyhow::Result;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-instr-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// 在指定 project / HOME 下跑 `jita agent config`，取 discovered_instructions。
fn discovered(project: &std::path::Path, home: &std::path::Path, claude: Option<&str>) -> Result<Vec<String>> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jita"));
    cmd.args(["agent", "config"]).current_dir(project).env("HOME", home);
    if let Some(v) = claude {
        cmd.env("JITA_INSTRUCTION_CLAUDE", v);
    } else {
        cmd.env_remove("JITA_INSTRUCTION_CLAUDE");
    }
    let out = cmd.output()?;
    anyhow::ensure!(
        out.status.success(),
        "config 失败：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout)?;
    Ok(v["discovered_instructions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x.as_str().map(str::to_owned))
        .collect())
}

#[test]
fn claude_md_is_a_fallback_when_agents_md_missing() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let project = root.join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;

    // 同目录同时有 AGENTS.md 和 CLAUDE.md → 只生效 AGENTS.md（preferAgents）
    std::fs::write(project.join("AGENTS.md"), "AGENT RULE")?;
    std::fs::write(project.join("CLAUDE.md"), "CLAUDE RULE")?;
    let d = discovered(&project, &home, None)?;
    assert_eq!(d.len(), 1, "同目录不应重复：{d:?}");
    assert!(d[0].ends_with("AGENTS.md"), "AGENTS.md 应优先：{d:?}");
    assert!(!d.iter().any(|p| p.ends_with("CLAUDE.md")));

    // 删掉 AGENTS.md，只剩 CLAUDE.md → 回退生效
    std::fs::remove_file(project.join("AGENTS.md"))?;
    let d = discovered(&project, &home, None)?;
    assert!(
        d.iter().any(|p| p.ends_with("CLAUDE.md")),
        "CLAUDE.md 应作为回退：{d:?}"
    );

    // 关闭 claude 开关 → CLAUDE.md 不再生效
    let d = discovered(&project, &home, Some("0"))?;
    assert!(
        !d.iter().any(|p| p.ends_with("CLAUDE.md")),
        "claude 关闭时不应读 CLAUDE.md：{d:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn global_claude_md_fallback_and_global_first() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let project = root.join("project");
    std::fs::create_dir_all(home.join(".claude"))?;
    std::fs::create_dir_all(&project)?;
    // 全局 config AGENTS.md 缺失，只有 ~/.claude/CLAUDE.md
    std::fs::write(home.join(".claude/CLAUDE.md"), "GLOBAL CLAUDE")?;
    std::fs::write(project.join("AGENTS.md"), "PROJECT AGENT")?;

    let d = discovered(&project, &home, None)?;
    assert!(
        d.iter().any(|p| p.contains(".claude/CLAUDE.md")),
        "全局 ~/.claude/CLAUDE.md 应回退生效：{d:?}"
    );
    assert!(
        d[0].contains(".claude/CLAUDE.md"),
        "global 应排在 project 之前（对齐 opencode 渲染顺序）：{d:?}"
    );

    // 全局 config AGENTS.md 存在时优先，不再读 ~/.claude/CLAUDE.md
    std::fs::create_dir_all(home.join(".config/jita"))?;
    std::fs::write(home.join(".config/jita/AGENTS.md"), "GLOBAL AGENT")?;
    let d = discovered(&project, &home, None)?;
    assert!(d.iter().any(|p| p.contains(".config/jita/AGENTS.md")), "{d:?}");
    assert!(!d.iter().any(|p| p.contains(".claude/CLAUDE.md")), "{d:?}");
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
