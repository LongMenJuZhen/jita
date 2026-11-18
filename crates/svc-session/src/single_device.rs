//! 单机本地仲裁接入（文档 01「部署形态」）。
//!
//! 单机时不需要 Cloudflare，仲裁者内置在 harnessd 里：租约永远归本机，
//! epoch 只在 harnessd 重启时 +1，状态存本地 SQLite（`harness-arbiter::local`）。
//! 不配置 coordinator、拔网线时，agent、检查点、崩溃恢复、浏览器、客户端都
//! 正常工作（除云端模型外）。
//!
//! 多机时 `harness-arbiter` 的同一份代码编译成 WASM 跑在 coordinator；
//! 从单机升级为多机只需把本地 epoch/名册迁过去（M3）。

use anyhow::Result;
use harness_arbiter::local::LocalArbiter;
use std::path::Path;

/// 取本次单机启动的会话 epoch。每次打开（即 harnessd 重启）都会 +1。
pub fn local_epoch(dir: &Path, session_id: &str) -> Result<u64> {
    let mut arbiter = LocalArbiter::open(&dir.join("arbiter.db"), "local")?;
    let lease = arbiter.lease(session_id)?;
    debug_assert_eq!(lease.holder_node, "local");
    Ok(lease.epoch)
}
