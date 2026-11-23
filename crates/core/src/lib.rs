//! 框架核心（文档 01/10）：负责设备之间同步和调度，不知道服务内部是什么。
//!
//! **不依赖任何具体服务，尤其不依赖 goose**。goose 只出现在
//! `jita-session`（agent 会话服务）里。
//!
//! - `session_log`：只追加日志（整帧 + fsync + CRC，残缺尾部截断）
//! - `recovery`：接管时的恢复计划与重做规则
//! - `replication` / `iroh_repl`：点对点复制
//! - `container` / `env` / `browser` / `checkpoint`：容器、环境、浏览器状态、快照
//! - `crypto` / `side_effect`：节点密钥学与外部副作用闸门
//! - 端侧模型（原 local_models）已拆成服务 crate `jita-local-models`，
//!   框架核心不包含具体服务（文档 11 阶段 5）。
//! - `arbiter` 依赖只用于单机本地仲裁的类型。

use std::path::{Path, PathBuf};

pub mod browser;
pub mod checkpoint;
pub mod config;
pub mod container;
pub mod coordinator;
pub mod crypto;
pub mod env;
pub mod iroh_repl;
pub mod recovery;
pub mod replication;
pub mod repl_live;
pub mod session_log;
pub mod side_effect;
pub mod tools;

/// 会话日志路径（框架核心公共工具，agent 会话服务与复制模块共用）。
pub fn log_path(dir: &Path, session_id: &str) -> PathBuf {
    dir.join(format!("{session_id}.hlog"))
}

pub use session_log::{Replay, SessionLog};
