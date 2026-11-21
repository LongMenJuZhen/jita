//! GUI（iced 0.14，feature `gui`）：节点 + 可选窗口。
//! 设计见 `docs/14-frontend.md`；数据与文件 IO 复用 `jita-core`。

pub mod app;
pub mod keys;
pub mod node;
pub mod state;
pub mod tray;
pub mod theme;
pub mod view;

/// 打开原生窗口。`open_settings` 供桌面验收脚本直接打开凭据页。
pub fn run(open_settings: bool) -> iced::Result {
    app::run(open_settings)
}
