//! 文档 15 阶段 R：agent frontmatter v2 解析细则（对齐 opencode
//! `config/markdown.ts` + `config/plugin/agent.ts`）的端到端验收。
//!
//! - frontmatter 容错 sanitize：值含未加引号冒号 / 前置 tag 时转 block scalar
//!   重试，避免整个 frontmatter 被丢弃（此前 `from_str` 失败即丢全部字段）；
//! - `expandPermissions`：只对 pathActions（read/edit/external_directory）的
//!   规则资源展开 `~` / `$HOME`，bash 等 shell 文本不改写。

use anyhow::Result;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-frontmatter-e2e-{}-{}",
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

fn cli_show(root: &PathBuf, home: &std::path::Path, id: &str) -> Result<Value> {
    let out = Command::new(bin())
        .args(["agent", "show", id])
        .current_dir(root)
        .env("HOME", home)
        .env("JITA_AGENT_ROOTS", root)
        .output()?;
    assert!(
        out.status.success(),
        "jita agent show 失败：{}\nstdout={}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// 未加引号冒号 / 前置 tag 的 frontmatter 值经 `jita agent show` 完整可见。
#[test]
fn agent_show_recovers_sanitized_frontmatter() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let agents = root.join("agent");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&agents)?;
    // description 含未加引号冒号（gray-matter 场景）+ 前置 tag
    std::fs::write(
        agents.join("reviewer.md"),
        "---\ndescription: Fix: the login bug\nmode: subagent\nsteps: 7\n---\nYou are a reviewer.",
    )?;
    let d = cli_show(&root, &home, "reviewer")?;
    assert_eq!(d["id"], "reviewer");
    assert_eq!(
        d["description"], "Fix: the login bug",
        "含冒号的 description 不应因 YAML 解析失败而丢失：{d}"
    );
    assert_eq!(d["steps"], 7, "其余 frontmatter 字段也应保留：{d}");
    assert_eq!(d["hidden"], false);

    // 前置 tag 的容错
    std::fs::write(
        agents.join("tagged.md"),
        "---\ndescription: [Beta] review diff\nmode: all\n---\nBody text",
    )?;
    let d2 = cli_show(&root, &home, "tagged")?;
    assert_eq!(d2["description"], "[Beta] review diff", "前置 tag 应容错：{d2}");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// expandPermissions：pathActions 规则资源展开 ~/$HOME，bash 规则不改写。
#[test]
fn agent_show_expands_home_only_for_path_action_rules() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let agents = root.join("agent");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&agents)?;
    let content = "\
---
description: path rules
permissions:
  - action: read
    resource: ~/secret
    effect: deny
  - action: edit
    resource: $HOME/notes/**
    effect: ask
  - action: bash
    resource: $HOME/private/**
    effect: deny
---
Body";
    std::fs::write(agents.join("pathguard.md"), content)?;
    let d = cli_show(&root, &home, "pathguard")?;
    let perms = d["permissions"].as_array().unwrap();
    let home_s = home.display().to_string();

    // 自定义规则按 resource 精确定位（permissions 还叠加了内建 default_rules）
    assert!(perms.iter().any(|p| p["action"] == "read"
        && p["resource"] == format!("{home_s}/secret") && p["effect"] == "deny"),
        "read(path action) 规则资源应展开 ~/：{perms:?}");
    assert!(perms.iter().any(|p| p["action"] == "edit"
        && p["resource"] == format!("{home_s}/notes/**") && p["effect"] == "ask"),
        "edit(path action) 规则资源应展开 $HOME/：{perms:?}");
    assert!(perms.iter().any(|p| p["action"] == "bash"
        && p["resource"] == "$HOME/private/**"),
        "bash(非 path action) 规则资源不应改写 shell 文本：{perms:?}");

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
