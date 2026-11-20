//! GUI 状态逻辑的可见证据（不是界面单元测试）：agent 注册表、选择、@ 提及。
//! 真窗口的键鼠/截图验收因桌面锁屏另行说明，见 docs/desktop-story-report.md。

use jita::gui::state::{Message, Overlay, State, update};

#[test]
fn agent_registry_is_loaded_and_selection_updates_state() {
    let mut state = State::new();
    assert_eq!(state.agent_registry.all().len(), 7, "内置 7 个 agent");
    assert!(state.agent().is_some(), "默认 agent 可解析");
    assert_eq!(state.overlay, Overlay::None);

    let _ = update(&mut state, Message::OpenAgentSelect);
    assert_eq!(state.overlay, Overlay::AgentSelect);
    let _ = update(&mut state, Message::SelectAgent("plan".into()));
    assert_eq!(state.agent_id, "plan");
    assert_eq!(state.overlay, Overlay::None);
    assert_eq!(state.agent().unwrap().name, "Plan");
    assert!(state.notice.as_deref().unwrap().contains("Plan"));

    // 子 agent 只能通过 @ 提及解析
    assert_eq!(state.agent_registry.mentioned("@general 请搜索").unwrap().id, "general");
    assert!(state.agent_registry.mentioned("@build 请写代码").is_none());
}

#[test]
fn mention_completion_filters_hidden_agents_and_pick_replaces_token() {
    let mut state = State::new();
    let _ = update(&mut state, Message::Draft("@gen".into()));
    assert!(
        state.mentions.iter().any(|m| m == "@general"),
        "补全应含 @general：{:?}",
        state.mentions
    );
    assert!(
        !state.mentions.iter().any(|m| m == "@title"),
        "hidden agent 不进补全：{:?}",
        state.mentions
    );
    let _ = update(&mut state, Message::PickMention("@general".into()));
    assert_eq!(state.draft, "@general ");
    assert!(state.mentions.is_empty());
    let _ = update(&mut state, Message::Draft("没有提及".into()));
    assert!(state.mentions.is_empty());
}

#[test]
fn timeline_projects_permission_todo_and_hook_cards_from_session_log() {
    use jita::gui::node::TimelineRow;
    use jita_core::SessionLog;
    use jita_protocol::RecordKind;
    use serde_json::json;

    let dir = std::env::temp_dir().join(format!("jita-f-timeline-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = jita_core::log_path(&dir, "s1");
    let (mut log, _) = SessionLog::open(&path, "s1", 0).unwrap();
    log.append(
        RecordKind::ClientInstruction,
        json!({"permission": {"id": "p1", "action": "shell", "resources": ["rm -rf /"], "message": "允许？"}}),
        |_| {},
    )
    .unwrap();
    log.append(
        RecordKind::ClientInstruction,
        json!({"permission_denied": {"tool": "write", "action": "write", "resource": "a.txt", "agent": "plan"}}),
        |_| {},
    )
    .unwrap();
    log.append(
        RecordKind::ToolIntent,
        json!({"tool": "todo", "args": {"todos": [
            {"content": "写测试", "status": "in_progress", "priority": "high"},
            {"content": "跑全量", "status": "pending", "priority": "med"}
        ]}, "command": "todo", "idempotency_key": "k1"}),
        |_| {},
    )
    .unwrap();
    log.append(
        RecordKind::ClientInstruction,
        json!({"hook": {"tool": "write_file", "feedback": [
            "[hook] tool.before write_file", "[hook] tool.after write_file (12 chars)"
        ]}}),
        |_| {},
    )
    .unwrap();
    drop(log);

    let rows = jita::gui::node::NodeHandle::new(dir.clone()).timeline("s1");
    assert!(rows.iter().any(|r| matches!(
        r,
        TimelineRow::Permission { status, action, .. }
            if status == "待批准" && action == "shell"
    )));
    assert!(rows.iter().any(|r| matches!(
        r,
        TimelineRow::Permission { status, .. } if status == "已拒绝"
    )));
    assert!(rows.iter().any(|r| matches!(r, TimelineRow::Todo(items) if items.len() == 2)));
    assert!(rows.iter().any(|r| matches!(r, TimelineRow::Hook(t) if t.contains("tool.before"))));
    let _ = std::fs::remove_dir_all(&dir);
}

