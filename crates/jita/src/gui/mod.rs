//! GUI（egui + wgpu，feature `gui`）：三栏界面 + 「凭据」配置页。
//!
//! 绘制逻辑在 `ui`，窗口生命周期在这里。数据与文件 IO 复用
//! `harness-core::config`（与守护进程同一份代码）。

pub mod app;
pub mod ui;
