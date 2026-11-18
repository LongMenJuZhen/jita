//! coordinator 兼容层：仲裁逻辑已迁到 [`harness_arbiter`]（文档 01/10）。
//!
//! 单机时 harnessd 直接依赖 `harness-arbiter`（本地仲裁）；多机时
//! `crates/coordinator-worker` 把同一份仲裁代码编译成 WASM 跑在 Cloudflare
//! Durable Objects 里。这里只做重导出，保证 `harness_coordinator::*` 的调用方
//! 无需改动。

pub use harness_arbiter::*;
