//! `harnessd`：节点守护进程的组装层（文档 01/10）。
//!
//! 二进制 `src/main.rs` 把框架核心（`harness-core`）、仲裁者（`harness-arbiter`）
//! 和各服务（当前只有 `harness-session`）拼起来。这里重导出，保持
//! `harnessd::*` 的调用方（CLI 与验收测试）路径不变。
//!
//! 正确性核心（文档 02）在 `harness-core::session_log` / `recovery`：
//! - 整帧写完 + crc 正确 + fsync 返回才算「已提交」；
//! - 重启重放、残缺尾部截断、未完成调用按重做规则处理；
//! - 已有完成记录的意图绝不重做。

// 框架核心（不依赖 goose）与服务层分别重导出。
pub use harness_core::*;
pub use harness_session::*;
