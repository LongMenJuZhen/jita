//! agent 会话服务（文档 01/10）：MVP 里唯一的有状态服务。
//!
//! goose 的 GDK（agent 循环、模型客户端）只出现在这个 crate 里；框架核心
//! `jita-core` 不依赖它。会话日志、检查点、浏览器状态、复制、凭据都在
//! `jita-core`，这里只负责把 goose 的状态机接到会话日志上。

pub mod agent;
pub mod agent_runtime;
pub mod gdk;
pub mod provider;
pub mod single_device;

pub use agent::{run_m0, M0Config, RunReport};
pub use single_device::local_epoch;
