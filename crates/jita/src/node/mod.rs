//! 本机节点（文档 11 阶段 4）：`jita daemon` 的 iroh 监听与 `jita status` 的
//! 本机扫描。单机模式下节点就是本机（`local`），会话数据在本地目录。

pub mod daemon;
pub mod mcp;
pub mod multi;
pub mod ops;
pub mod scan;

/// 本机节点名：单机部署形态下 driver / 热备都是这一台（docs/01「部署形态」）。
pub const LOCAL_NODE: &str = "local";

/// 会话目录默认值：`$HOME/jita/sessions`。
/// 可用 `JITA_SESSIONS_DIR` 覆盖（测试 / 多实例）。
pub fn default_sessions_dir() -> std::path::PathBuf {
    if let Some(d) = std::env::var_os("JITA_SESSIONS_DIR") {
        return std::path::PathBuf::from(d);
    }
    match std::env::var_os("HOME") {
        Some(home) => std::path::PathBuf::from(home).join("jita").join("sessions"),
        // 没有 HOME（容器等场景）退回当前目录
        None => std::path::PathBuf::from("."),
    }
}
