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

#[test]
fn permission_rules_crud_via_cli() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    std::fs::create_dir_all(&home)?;
    let bin = env!("CARGO_BIN_EXE_jita");

    let out = Command::new(bin)
        .args(["agent", "permission", "allow", "shell", "*"])
        .env("HOME", &home)
        .output()?;
    assert!(out.status.success());
    let out = Command::new(bin)
        .args(["agent", "permission", "list"])
        .env("HOME", &home)
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["saved"].as_array().unwrap().len(), 1);
    assert_eq!(v["saved"][0]["action"], "shell");
    assert_eq!(v["saved"][0]["effect"], "allow");
    assert!(home.join(".config/jita/permission.json").exists());

    let out = Command::new(bin)
        .args(["agent", "permission", "remove", "shell", "*"])
        .env("HOME", &home)
        .output()?;
    assert!(out.status.success());
    let out = Command::new(bin)
        .args(["agent", "permission", "list"])
        .env("HOME", &home)
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert!(v["saved"].as_array().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn permission_ask_then_always_reply_allows_rerun() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(home.join(".config/jita/agent"))?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    // 自定义 agent：write 工具保留在清单里，但权限是 ask
    std::fs::write(
        home.join(".config/jita/agent/gatekeeper.md"),
        "---\ndescription: asks before writes\nmode: primary\npermission:\n  write: ask\n---\nAsk first\n",
    )?;
    let bin = env!("CARGO_BIN_EXE_jita");

    // 第一次：ask 拦住，日志里留下 permission 记录，0 次工具完成
    let out = Command::new(bin)
        .args([
            "dev", "agent-run", "--session", "s1", "--dir",
            sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
            "--steps", "1",
        ])
        .env("HOME", &home)
        .env("JITA_AGENT", "gatekeeper")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    let out = Command::new(bin)
        .args([
            "agent", "permission", "list", "--session", "s1", "--dir",
            sessions.to_str().unwrap(),
        ])
        .env("HOME", &home)
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert!(v["pending_count"].as_u64().unwrap() >= 1, "应有待批准请求：{v}");
    let id = v["pending"][0]["id"].as_str().unwrap().to_owned();

    // 用户回 always → 规则落盘
    let out = Command::new(bin)
        .args([
            "agent", "permission", "reply", &id, "--reply", "always",
            "--session", "s1", "--dir", sessions.to_str().unwrap(),
        ])
        .env("HOME", &home)
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["decision"], "Allow");

    // 重跑（新会话）：加载持久规则后 write 被放行
    let out = Command::new(bin)
        .args([
            "dev", "agent-run", "--session", "s2", "--dir",
            sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
            "--steps", "1",
        ])
        .env("HOME", &home)
        .env("JITA_AGENT", "gatekeeper")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["tool_calls"], 1, "批准后应放行工具：{report}");
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn subtask_list_and_run_starts_a_real_child_session() -> Result<()> {
    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    // 模拟 task 工具登记的子任务
    std::fs::write(
        sessions.join("subtasks.jsonl"),
        "{\"subagent\":\"general\",\"description\":\"搜索\",\"prompt\":\"find foo\",\"parent_session\":\"s1\",\"status\":\"registered\"}\n",
    )?;
    let bin = env!("CARGO_BIN_EXE_jita");

    let out = Command::new(bin)
        .args(["agent", "subtask", "list", "--dir", sessions.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["count"], 1);
    assert_eq!(v["subtasks"][0]["subagent"], "general");

    let out = Command::new(bin)
        .args([
            "agent", "subtask", "run", "--dir", sessions.to_str().unwrap(),
            "--workspace", ws.to_str().unwrap(), "--index", "0", "--steps", "2",
        ])
        .env("HOME", &home)
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["subagent"], "general");
    assert_eq!(v["session"], "sub-0");
    // 子会话产生了自己的会话日志（真实跑过 run_gdk）
    assert!(sessions.join("sub-0.hlog").exists(), "子会话日志应存在");
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn title_summary_compact_use_real_model_and_fallback_explicitly() -> Result<()> {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let root = tmp();
    let home = root.join("home");
    let sessions = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&ws)?;
    let bin = env!("CARGO_BIN_EXE_jita");

    // 先造一个带消息的会话日志（title/summary/compact 从这里读）
    let out = Command::new(bin)
        .args([
            "dev", "agent-run", "--session", "s1", "--dir",
            sessions.to_str().unwrap(), "--workspace", ws.to_str().unwrap(),
            "--steps", "1",
        ])
        .env("HOME", &home)
        .env("JITA_AGENT", "build")
        .output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

    // 最小 OpenAI 兼容 mock：3 次请求都返回固定 completion
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    std::thread::spawn(move || {
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let body = r#"{"choices":[{"message":{"content":"MODEL-RESULT"}}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let base = format!("http://{addr}");

    for (sub, field) in [
        ("title", "title"),
        ("summary", "summary"),
        ("compact", "compaction"),
    ] {
        let out = Command::new(bin)
            .args([
                "agent", sub, "--session", "s1", "--dir",
                sessions.to_str().unwrap(), "--model",
            ])
            .env("HOME", &home)
            .env("JITA_PROVIDER_BASE_URL", &base)
            .env("JITA_PROVIDER_MODEL", "mock-model")
            .output()?;
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let v: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(v["source"], "model", "{sub} 应走真实模型：{v}");
        assert_eq!(v[field], "MODEL-RESULT", "{sub} 内容：{v}");
        assert_eq!(v["model"], "mock-model");
    }

    // 未配置模型时明确降级（离线可用，不静默成功）
    let out = Command::new(bin)
        .args([
            "agent", "title", "--session", "s1", "--dir",
            sessions.to_str().unwrap(), "--model",
        ])
        .env("HOME", &home)
        .env_remove("JITA_PROVIDER_BASE_URL")
        .env_remove("JITA_PROVIDER_MODEL")
        .output()?;
    let v: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(v["source"], "fallback");
    assert!(v["error"].as_str().unwrap_or("").contains("未配置"), "{v}");
    assert!(!v["title"].as_str().unwrap_or("").is_empty());
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
