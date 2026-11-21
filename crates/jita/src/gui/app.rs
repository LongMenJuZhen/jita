//! iced 0.14 程序组装：`State` / `Message` / `update` / `view` + 订阅。

use iced::{Font, Size, Subscription, window};
use std::time::Duration;

use crate::gui::state::{Message, State, update};
use crate::gui::theme;
use crate::gui::view::view;

pub fn run(open_settings: bool) -> iced::Result {
    // 托盘：关闭窗口只隐藏，托盘图标可唤回 / 退出
    let (tray_tx, tray_rx) = std::sync::mpsc::channel();
    let _tray = crate::gui::tray::start(tray_tx);
    let tray_rx = std::sync::Arc::new(std::sync::Mutex::new(tray_rx));

    let mut app = iced::application(
        move || {
            let mut state = State::new();
            state.tray_rx = Some(tray_rx.clone());
            if open_settings {
                state.overlay = crate::gui::state::Overlay::Settings;
            }
            state
        },
        update,
        view,
    )
    .title("Jita")
    .exit_on_close_request(false)
    .theme(app_theme)
    .window(window::Settings {
        size: Size::new(1280.0, 800.0),
        min_size: Some(Size::new(1100.0, 700.0)),
        ..Default::default()
    })
    .subscription(app_subscription);

    // 显式加载 CJK 字体：避免中文变方块。运行时经 fontconfig 找系统字体文件，
    // 不把 16MB 字体嵌进二进制。
    if let Some(bytes) = cjk_font() {
        app = app.font(bytes).default_font(Font::with_name("Noto Sans CJK SC"));
    } else {
        app = app.default_font(Font::with_name("Noto Sans CJK SC"));
    }
    app.run()
}

fn cjk_font() -> Option<&'static [u8]> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}", "Noto Sans CJK SC"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?;
    let bytes = std::fs::read(path.trim()).ok()?;
    Some(Box::leak(bytes.into_boxed_slice()))
}

fn app_theme(_state: &State) -> iced::Theme {
    theme::theme()
}

fn app_subscription(_state: &State) -> Subscription<Message> {
    Subscription::batch([
        iced::time::every(Duration::from_millis(200)).map(|_| Message::Tick),
        iced::window::close_requests().map(Message::WindowCloseRequested),
        iced::event::listen().map(Message::Event),
    ])
}
