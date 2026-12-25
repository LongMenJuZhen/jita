//! Jita 多机 coordinator（Cloudflare Worker + Durable Objects）。
//!
//! - `lease`：纯租约状态机，native 与 wasm32 都能编译，单元测试直接跑；
//! - `presence`：纯节点在线状态（心跳 / 离线判定），同样 native 可测；
//! - `cloud`：仅 wasm32 编入，Worker 入口 + `SessionDO` / `PoolDO`。

pub mod lease;
pub mod presence;

#[cfg(target_arch = "wasm32")]
pub mod cloud;
