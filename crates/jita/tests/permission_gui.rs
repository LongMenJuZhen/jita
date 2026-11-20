//! 文档 15 阶段 G：GUI「总是允许」按钮的可见证据。
//! 单独一个文件 = 独立测试进程，文件内只有这一个测试，
//! 因此修改全局 HOME 不会与其他并行测试产生数据竞争。

use jita::gui::state::{Message, State, update};

#[test]
fn permission_always_button_persists_an_allow_rule() {
    // SAFETY: 本文件是独立测试二进制，且只有这一个测试，无其他线程读环境变量。
    let dir = std::env::temp_dir().join(format!("jita-gui-perm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    unsafe { std::env::set_var("HOME", &dir) };

    let mut state = State::new();
    let _ = update(
        &mut state,
        Message::PermissionAlways {
            action: "shell".into(),
            resource: "*".into(),
        },
    );
    assert!(
        state.notice.as_deref().unwrap().contains("总是允许 shell *"),
        "应给出可见提示：{:?}",
        state.notice
    );
    let saved = jita_agent::permission::load_saved(&jita_agent::permission::saved_path());
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].action, "shell");
    assert_eq!(
        saved[0].effect,
        jita_agent::permission::PermissionEffect::Allow
    );
    let _ = std::fs::remove_dir_all(&dir);
}
