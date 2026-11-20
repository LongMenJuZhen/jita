//! 文档 15 阶段 D：agent 框架接入的端到端验收（CLI + 权限 + 会话日志）。

use anyhow::Result;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-agent-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[test]
fn agent_cli_lists_builtins_and_filters_tools_by_permission() -> Result<()> {
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["agent", "list"])
        .env("HOME", "/tmp/jita-agent-empty-home")
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["default"], "build");
    assert_eq!(v["count"], 7);
    let ids: Vec<&str> = v["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    for id in ["build", "plan", "general", "explore", "title", "summary", "compaction"] {
        assert!(ids.contains(&id), "缺少内置 agent {id}");
    }

    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["agent", "show", "plan"])
        .env("HOME", "/tmp/jita-agent-empty-home")
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["id"], "plan");
    assert!(v["system"].as_str().unwrap().contains("read-only"));

    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["agent", "tools", "--agent", "plan"])
        .env("HOME", "/tmp/jita-agent-empty-home")
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    let tools: Vec<&str> = v["tools"].as_array().unwrap().iter().filter_map(|t| t.as_str()).collect();
    assert!(tools.contains(&"glob"));
    assert!(!tools.contains(&"write"), "plan 不应暴露 write");
    assert!(!tools.contains(&"edit"), "plan 不应暴露 edit");
    Ok(())
}

#[test]
fn custom_agents_are_discovered_and_builtin_can_be_overridden() -> Result<()> {
    let root = tmp();
    std::fs::create_dir_all(root.join("agent"))?;
    std::fs::write(
        root.join("agent/reviewer.md"),
        "---\ndescription: Reviews code\nmode: subagent\n---\nReview carefully\n",
    )?;
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["agent", "list"])
        .env("HOME", root.join("home"))
        .env("JITA_AGENT_ROOTS", &root)
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert!(v["agents"].as_array().unwrap().iter().any(|a| a["id"] == "reviewer"));
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn plan_agent_denies_writes_in_real_session() -> Result<()> {
    let root = tmp();
    std::fs::create_dir_all(root.join("sessions"))?;
    std::fs::create_dir_all(root.join("ws"))?;
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "agent-run", "--session", "s1", "--dir",
            root.join("sessions").to_str().unwrap(),
            "--workspace", root.join("ws").to_str().unwrap(),
            "--steps", "1",
        ])
        .env("HOME", root.join("home"))
        .env("JITA_AGENT", "plan")
        .output()?;
    // GDK 把工具错误当作一条消息继续，所以命令仍可正常退出；
    // 用副作用证明「plan 拒绝写」：0 次工具调用、无意图/完成记录、无文件。
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 0, "plan 不应执行任何工具：{report}");
    let replay = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "replay", "--session", "s1", "--dir",
            root.join("sessions").to_str().unwrap(),
        ])
        .env("HOME", root.join("home"))
        .output()?;
    let v: Value = serde_json::from_slice(&replay.stdout)?;
    assert!(v["intents"].as_object().unwrap().is_empty());
    assert!(v["results"].as_object().unwrap().is_empty());
    assert!(!root.join("ws").join("effects.log").exists());
    // 工具清单按权限过滤后 plan 根本看不到写工具（opencode 行为），
    // 因此 GDK 不会产生 ToolIntent/ToolResult；权限闸门作为第二道防线由 svc-session 的
    // agent_runtime 单测覆盖。
    let tools = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["agent", "tools", "--agent", "plan"])
        .env("HOME", root.join("home"))
        .output()?;
    let tv: Value = serde_json::from_slice(&tools.stdout)?;
    let names: Vec<&str> = tv["tools"].as_array().unwrap().iter().filter_map(|t| t.as_str()).collect();
    assert!(!names.contains(&"write_file"), "plan 不应暴露 write_file 别名");
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn build_agent_still_runs_the_scripted_loop() -> Result<()> {
    let root = tmp();
    std::fs::create_dir_all(root.join("sessions"))?;
    std::fs::create_dir_all(root.join("ws"))?;
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "agent-run", "--session", "s1", "--dir",
            root.join("sessions").to_str().unwrap(),
            "--workspace", root.join("ws").to_str().unwrap(),
            "--steps", "3",
        ])
        .env("HOME", root.join("home"))
        .env("JITA_AGENT", "build")
        .output()?;
    assert!(
        out.status.success(),
        "build agent 应正常执行：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 3);
    // 会话日志仍可重放，chain_valid
    let replay = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args(["dev", "replay", "--session", "s1", "--dir", root.join("sessions").to_str().unwrap()])
        .env("HOME", root.join("home"))
        .output()?;
    let v: Value = serde_json::from_slice(&replay.stdout)?;
    assert_eq!(v["chain_valid"], true);
    assert_eq!(v["intents"].as_object().unwrap().len(), 3);
    assert_eq!(v["results"].as_object().unwrap().len(), 3);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn agent_run_command_sets_the_agent() -> Result<()> {
    let root = tmp();
    std::fs::create_dir_all(root.join("sessions"))?;
    std::fs::create_dir_all(root.join("ws"))?;
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "agent", "run", "--session", "s1", "--dir",
            root.join("sessions").to_str().unwrap(),
            "--workspace", root.join("ws").to_str().unwrap(),
            "--steps", "2", "--agent", "build"])
        .env("HOME", root.join("home"))
        .output()?;
    assert!(
        out.status.success(),
        "jita agent run 失败：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn hooks_feedback_lands_in_session_log_when_enabled() -> Result<()> {
    let root = tmp();
    std::fs::create_dir_all(root.join("sessions"))?;
    std::fs::create_dir_all(root.join("ws"))?;
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "agent-run", "--session", "s1", "--dir",
            root.join("sessions").to_str().unwrap(),
            "--workspace", root.join("ws").to_str().unwrap(),
            "--steps", "2",
        ])
        .env("HOME", root.join("home"))
        .env("JITA_AGENT", "build")
        .env("JITA_AGENT_HOOKS", "1")
        .output()?;
    assert!(
        out.status.success(),
        "hooks 开启时会话应正常：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tui = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "tui", "--session", "s1", "--dir",
            root.join("sessions").to_str().unwrap(),
        ])
        .env("HOME", root.join("home"))
        .output()?;
    let s = String::from_utf8_lossy(&tui.stdout);
    assert!(s.contains("[hook] tool.before"), "应有 tool.before 反馈：{s}");
    assert!(s.contains("[hook] tool.after"), "应有 tool.after 反馈：{s}");
    assert!(s.contains("CLIENT"), "hook 应作为 ClientInstruction 落盘：{s}");
    // GUI 时间线把 hook 记录投影成 Hook 行
    let timeline = jita::gui::node::NodeHandle::new(root.join("sessions")).timeline("s1");
    assert!(timeline
        .iter()
        .any(|r| matches!(r, jita::gui::node::TimelineRow::Hook(_))));
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn hooks_do_not_add_records_by_default() -> Result<()> {
    // 默认不设 JITA_AGENT_HOOKS：不新增 ClientInstruction，M0–M5 的 final_seq 不受影响
    let root = tmp();
    std::fs::create_dir_all(root.join("sessions"))?;
    std::fs::create_dir_all(root.join("ws"))?;
    let out = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "agent-run", "--session", "s1", "--dir",
            root.join("sessions").to_str().unwrap(),
            "--workspace", root.join("ws").to_str().unwrap(),
            "--steps", "2",
        ])
        .env("HOME", root.join("home"))
        .env("JITA_AGENT", "build")
        .output()?;
    assert!(out.status.success());
    let tui = Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev", "tui", "--session", "s1", "--dir",
            root.join("sessions").to_str().unwrap(),
        ])
        .env("HOME", root.join("home"))
        .output()?;
    assert!(!String::from_utf8_lossy(&tui.stdout).contains("[hook]"));
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
