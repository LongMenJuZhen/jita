//! Jita 本机共享核心：profile 配置、coordinator 客户端。
//!
//! 不依赖 GUI；CLI、MCP、Tauri 都从这里读取配置和调用操作。

pub mod coordinator;
pub mod profile;
