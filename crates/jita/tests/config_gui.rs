//! 文档 15 阶段 H：GUI 状态应用 config.toml 内联 agents 的可见证据。
//! 单独一个文件 = 独立测试进程，文件内只有这一个测试，
//! 因此修改全局 `JITA_CONFIG_DIR` 不会与其他并行测试产生数据竞争。

use jita::gui::state::State;

#[test]
fn config_inline_agents_appear_in_gui_registry() {
    // SAFETY: 本文件是独立测试二进制，且只有这一个测试，无其他线程读环境变量。
    let dir = std::env::temp_dir().join(format!("jita-config-gui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = dir.join("cfg");
    let home = dir.join("home");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        cfg.join("config.toml"),
        r#"
default_agent = "writer"

[agents.writer]
description = "Writes docs"
mode = "primary"

[agents.reviewer]
description = "Reviews code"
mode = "subagent"

[agents.gone]
disabled = true
"#,
    )
    .unwrap();
    unsafe {
        std::env::set_var("JITA_CONFIG_DIR", &cfg);
        std::env::set_var("HOME", &home);
    }

    let state = State::new();
    assert_eq!(state.agent_registry.default_id, "writer", "default_agent 应生效");
    assert!(
        state.agent_registry.get("writer").is_some(),
        "内联 primary agent 应出现在 GUI 注册表（选择浮层可见）"
    );
    assert!(
        state.agent_registry.get("reviewer").is_some(),
        "内联 subagent 应出现在 GUI 注册表（@ 提及可解析）"
    );
    // disabled 的内联 agent 不应被注册
    assert!(state.agent_registry.get("gone").is_none());
    // 默认 agent 可解析（config 定义的 agent name 默认等于 id）
    assert_eq!(state.agent().unwrap().id, "writer");
    assert_eq!(state.agent().unwrap().description, "Writes docs");
    let _ = std::fs::remove_dir_all(&dir);
}
