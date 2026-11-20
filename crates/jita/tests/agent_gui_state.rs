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
