//! `jita`：唯一的用户二进制（文档 11 重整方案）——本机节点 + 可选 GUI。
//!
//! - `cli`：clap 定义（`--help` 只面向用户：`daemon` / `status` / `dev`）。
//! - `dev`：开发与验收子命令（script-run / agent-run / replay / …）。
//! - `link`：客户端与节点的控制面协议（指令收件箱、iroh 直连）。
//! - `gui`：egui + wgpu 窗口（feature `gui`，`--no-default-features` 构建无头版）。

pub mod agent_cli;
pub mod cli;
pub mod cloud;
pub mod dev;
pub mod link;
pub mod node;

#[cfg(feature = "gui")]
pub mod gui;

// 端侧模型服务（文档 10：无状态服务），feature local-models 接入
#[cfg(feature = "local-models")]
pub use jita_local_models as local_models;
