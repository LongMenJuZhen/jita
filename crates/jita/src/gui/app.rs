//! iced 0.14 程序组装：`State` / `Message` / `update` / `view` + 订阅。

use iced::futures::{SinkExt, Stream};
use iced::{Font, Size, Subscription, window};
use std::hash::Hash;
use std::pin::Pin;
use std::time::Duration;

use crate::gui::node::NodeHandle;
use crate::gui::state::{Message, State, update};
use crate::gui::theme;
use crate::gui::view::view;
use crate::node::ops::WaitOutcome;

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

fn app_subscription(state: &State) -> Subscription<Message> {
    Subscription::batch([
        // 事件驱动：后台用执行器 `WaitFor { AnyEventAfter }` 等当前会话的新记录。
        // 1 秒超时只作兜底：其他会话、托盘命令或外部进程可能直接改会话目录，
        // 这些变化不经过当前会话的等待条件；固定 200ms 轮询已删除。
        Subscription::run_with(
            WatchKey {
                node: state.node.clone(),
                session: state.selected.clone(),
            },
            watch_sessions,
        ),
        iced::window::close_requests().map(Message::WindowCloseRequested),
        // 默认的 listen 只收没被控件捕获的事件；输入框聚焦时 Ctrl+. 会被它当成
        // 文字捕获，快捷键就失效（kwin 验收 S5）。修饰键变化和带 Ctrl 的按键
        // 无论是否被捕获都转给快捷键处理。
        iced::event::listen_with(|event, status, _window| {
            use iced::keyboard;
            match &event {
                iced::Event::Keyboard(keyboard::Event::ModifiersChanged(_)) => Some(event),
                iced::Event::Keyboard(keyboard::Event::KeyPressed { modifiers, .. })
                    if modifiers.command() =>
                {
                    Some(event)
                }
                _ if status == iced::event::Status::Ignored => Some(event),
                _ => None,
            }
        })
        .map(Message::Event),
    ])
}

#[derive(Clone, Hash)]
struct WatchKey {
    node: NodeHandle,
    session: Option<String>,
}

fn watch_sessions(
    key: &WatchKey,
) -> Pin<Box<dyn Stream<Item = Message> + Send + 'static>> {
    let node = key.node.clone();
    let session = key.session.clone();
    Box::pin(iced::stream::channel(4, async move |mut sender| loop {
        let node = node.clone();
        let session = session.clone();
        let outcome = tokio::task::spawn_blocking(move || match session {
            Some(session) => {
                let seq = node
                    .sessions()
                    .into_iter()
                    .find(|summary| summary.session_id == session)
                    // SessionSummary 的 last_seq 是“下一个 seq”；AnyEventAfter 要的是
                    // 最后一条已看到的记录 seq，所以减一。
                    .map(|summary| summary.last_seq.saturating_sub(1))
                    .unwrap_or(0);
                node.wait_for_new_event(&session, seq, Duration::from_secs(1))
            }
            // 没有选中会话时只保留 1 秒兜底，让新建/外部写入的会话能被发现。
            None => {
                std::thread::sleep(Duration::from_secs(1));
                WaitOutcome::TimedOut
            }
        })
        .await;
        match outcome {
            Ok(WaitOutcome::Changed) => {}
            // 等待失败不能马上重试：会话可能正被外部删除，或日志暂时不可读。
            // 退避一秒后仍发一次 Tick，让界面有机会把错误状态反映出来。
            Ok(WaitOutcome::Failed) | Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            Ok(WaitOutcome::TimedOut) => {}
        }
        if sender.send(Message::Tick).await.is_err() {
            break;
        }
    }))
}
