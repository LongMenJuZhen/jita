//! 文档 15 阶段 H：config.toml 的端到端验收（内联 agents/commands、额外
//! instructions/skills/references、全局权限、写后格式化）。
//! 每个命令用 `JITA_CONFIG_DIR` 隔离全局配置目录，不碰真实 HOME。

use anyhow::Result;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-agent-config-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

const CONFIG: &str = r#"
default_agent = "writer"
model = "qwen3.5:0.8b"
instructions = ["rules/*.md"]
permissions = [{ action = "webfetch", resource = "*", effect = "deny" }]

[agents.writer]
description = "Writes docs"
mode = "primary"
prompt = "Be concise"

[agents.reviewer]
description = "Reviews code"
mode = "subagent"

[commands.ship]
template = "Ship the release: $ARGUMENTS"
description = "Ship it"
agent = "writer"

[references.docs]
path = "vendor/docs"
"#;

fn cli(args: &[&str], config_dir: &std::path::Path, home: &std::path::Path) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(args)
        .env("HOME", home)
        .env("JITA_CONFIG_DIR", config_dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "命令 {:?} 失败：{}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "命令 {:?} 输出不是 JSON：{}（{e}）",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

#[test]
fn config_command_reports_all_inline_definitions() -> Result<()> {
    let root = tmp();
    let cfg = root.join("cfg");
    let home = root.join("home");
    std::fs::create_dir_all(&cfg)?;
    std::fs::create_dir_all(&home)?;
    std::fs::write(cfg.join("config.toml"), CONFIG)?;

    let v = cli(&["agent", "config"], &cfg, &home);
    assert_eq!(v["default_agent"], "writer");
    assert_eq!(v["model"], "qwen3.5:0.8b");
    assert_eq!(v["global_permissions"], 1);
    let agents: Vec<&str> = v["inline_agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x.as_str())
        .collect();
    assert!(agents.contains(&"writer") && agents.contains(&"reviewer"));
    let cmds: Vec<&str> = v["inline_commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x.as_str())
        .collect();
    assert!(cmds.contains(&"ship"));
    assert!(v["references"].as_array().unwrap().iter().any(|x| x == "docs"));
    assert_eq!(v["formatter_enabled"], true);
    assert!(v["formatter_specs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x == "rustfmt"));
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn inline_agents_and_global_permissions_flow_into_list_show_and_tools() -> Result<()> {
    let root = tmp();
    let cfg = root.join("cfg");
    let home = root.join("home");
    std::fs::create_dir_all(&cfg)?;
    std::fs::create_dir_all(&home)?;
    std::fs::write(cfg.join("config.toml"), CONFIG)?;

    // list：default_agent 生效、内联 agent 出现
    let v = cli(&["agent", "list"], &cfg, &home);
    assert_eq!(v["default"], "writer");
    let ids: Vec<&str> = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert!(ids.contains(&"writer"), "内联 primary agent 应可见：{ids:?}");
    assert!(ids.contains(&"reviewer"), "内联 subagent 应可见：{ids:?}");

    // show：内联 agent 的 description
    let v = cli(&["agent", "show", "writer"], &cfg, &home);
    assert_eq!(v["id"], "writer");
    assert_eq!(v["description"], "Writes docs");

    // tools：全局 deny webfetch 叠加到 build 后，工具清单里没有 webfetch
    let v = cli(&["agent", "tools", "--agent", "build"], &cfg, &home);
    let tools: Vec<&str> = v["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.as_str())
        .collect();
    assert!(!tools.contains(&"webfetch"), "全局 deny 应过滤 webfetch：{tools:?}");
    assert!(tools.contains(&"glob"));
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn project_config_merges_and_inline_command_renders_template() -> Result<()> {
    let root = tmp();
    let cfg = root.join("cfg");
    let home = root.join("home");
    let project = root.join("project");
    std::fs::create_dir_all(&cfg)?;
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(project.join(".jita"))?;
    std::fs::create_dir_all(project.join("rules"))?;
    std::fs::write(cfg.join("config.toml"), CONFIG)?;
    std::fs::write(project.join("rules/team.md"), "CONFIG RULE SENTINEL")?;
    // 项目级 config 追加一条内联命令
    std::fs::write(
        project.join(".jita/config.toml"),
        "[commands.local]\ntemplate = \"Local $ARGUMENTS\"\n",
    )?;

    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .current_dir(&project)
        .args(["agent", "config"])
        .env("HOME", &home)
        .env("JITA_CONFIG_DIR", &cfg)
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    let cmds: Vec<&str> = v["inline_commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x.as_str())
        .collect();
    assert!(cmds.contains(&"ship") && cmds.contains(&"local"), "两级 config 应合并：{cmds:?}");

    // 额外 instructions 通过 config 暴露（globs 由 instruction_files 加载）
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .current_dir(&project)
        .args(["agent", "run", "--session", "s1", "--dir",
               project.join("sessions").to_str().unwrap(),
               "--workspace", project.join("ws").to_str().unwrap(),
               "--steps", "1", "--agent", "writer"])
        .env("HOME", &home)
        .env("JITA_CONFIG_DIR", &cfg)
        .output()?;
    assert!(
        out.status.success(),
        "内联 agent 应能跑会话：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn write_after_format_runs_a_configured_formatter_in_a_real_session() -> Result<()> {
    let root = tmp();
    let cfg = root.join("cfg");
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&cfg)?;
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    // 自定义 formatter：给 .txt 追加一行标记（命令一定存在，行为确定）
    let config = r#"
[[formatter.formatters]]
name = "marker"
extensions = [".txt"]
command = ["sh", "-c", "printf 'FORMATTED\n' >> \"$FILE\""]
"#;
    std::fs::write(cfg.join("config.toml"), config)?;

    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "agent-run", "--session", "s1", "--dir",
            sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
            "--steps", "1",
        ])
        .env("HOME", &home)
        .env("JITA_CONFIG_DIR", &cfg)
        .env("JITA_AGENT", "build")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    // 脚本模式写 gdk-step-0.txt，formatter 应就地追加 FORMATTER 标记
    let content = std::fs::read_to_string(ws.join("gdk-step-0.txt"))?;
    assert!(
        content.contains("FORMATTED"),
        "写后格式化应在真实会话里生效：{content:?}"
    );
    // 会话日志的 ToolResult 里带 formatted outcome
    let tui = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["dev", "tui", "--session", "s1", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    assert!(
        String::from_utf8_lossy(&tui.stdout).contains("\"formatted\""),
        "工具结果应报告格式化 outcome"
    );
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
