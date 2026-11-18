//! `harnessd`：每个节点一个 Rust 二进制（文档 01）。
//!
//! 当前进度：M0「单机 agent」的地基 —— 会话日志、恢复、工具与 TUI 骨架。
//! 不进容器，在宿主机上直接跑。M1 起接入 git tree 检查点、容器、浏览器状态。
//!
//! 正确性核心（文档 02）：
//! - 只有整帧写完 + crc 正确 + fsync 返回的记录才算「已提交」；
//! - 重启时从日志重放，残缺尾部截断，未完成的工具调用按重做规则处理；
//! - 已有完成记录的意图绝不重做。

pub mod agent;
pub mod browser;
pub mod checkpoint;
pub mod container;
pub mod crypto;
pub mod env;
pub mod gdk;
pub mod iroh_repl;
pub mod local_models;
pub mod provider;
pub mod recovery;
pub mod replication;
pub mod side_effect;
pub mod session_log;
pub mod tools;

pub use agent::{run_m0, M0Config, RunReport};
pub use session_log::{Replay, SessionLog};
