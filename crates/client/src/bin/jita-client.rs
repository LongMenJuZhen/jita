//! M5 原生桌面窗口（eframe + wgpu，docs/05 / 09）。
//!
//! `cargo build -p harness-client --bin jita-client` 产出真正的原生窗口二进制；
//! 运行需要 X11/Wayland 图形环境。UI 布局复用 `ui::render`（三栏 248/760/368），
//! 与无窗口布局 pass 用的是同一套代码。
//!
//! 点击产生的 `ClientCommand` 由 `ClientNode` 经 iroh 直连发给 driver/热备，
//! 这里先收集到本地 pending 队列（窗口运行时再接异步节点连接）。
//!
//! `--open-settings` 打开「凭据」配置页（docs/09），用于无人工干预的窗口验收。

use eframe::egui;
use harness_client::{ClientCommand, SessionSummary, ui::{AppState, ReplicaStatus, render}};
use harness_core::config::SettingsState;

struct JitaApp {
    state: AppState,
    pending: Vec<ClientCommand>,
    /// >0 时渲染这么多帧后自动关窗，用于无人工干预的窗口验收
    smoke_frames: usize,
    frames: usize,
}

impl JitaApp {
    fn new(smoke_frames: usize, open_settings: bool) -> Self {
        let state = AppState {
            pool_name: "my-pool".into(),
            selected: Some("s1".into()),
            driver: Some("mac-vm".into()),
            epoch: 3,
            replica: ReplicaStatus::Synced("pc".into()),
            sessions: vec![
                SessionSummary {
                    session_id: "s1".into(),
                    last_seq: 42,
                    driver: Some("mac-vm".into()),
                },
                SessionSummary {
                    session_id: "s2".into(),
                    last_seq: 7,
                    driver: None,
                },
            ],
            needs_you: vec!["批准一次 git push".into()],
            notifications: vec!["发生替补 · epoch 3 → 4".into()],
            // 从本机 provider.toml 载入「凭据」配置页
            settings: SettingsState::load_default(),
            settings_open: open_settings,
            ..Default::default()
        };
        Self {
            state,
            pending: Vec::new(),
            smoke_frames,
            frames: 0,
        }
    }
}

impl eframe::App for JitaApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.frames == 0 {
            eprintln!("jita-client: first frame on native viewport");
            if self.state.settings_open {
                eprintln!("jita-client: settings page open");
            }
        }
        // 同一套三栏布局，原生窗口与无窗口验收共用；render 收 &mut AppState
        self.pending.extend(render(ui, &mut self.state));
        // 指令待由 ClientNode 经 iroh 发出；窗口退出前保留去重所需的 requestId
        if !self.pending.is_empty() {
            egui::Window::new("待发送指令")
                .anchor(egui::Align2::RIGHT_BOTTOM, [-16.0, -16.0])
                .show(ui.ctx(), |ui| {
                    ui.label(format!("{} 条指令待经 iroh 发送", self.pending.len()));
                    for c in &self.pending {
                        ui.monospace(&c.request_id);
                    }
                });
        }
        self.frames += 1;
        if self.smoke_frames > 0 && self.frames >= self.smoke_frames {
            // 真实 viewport 尺寸 > 0 才说明窗口确实被创建并渲染了
            let size = ui.ctx().viewport_rect().size();
            eprintln!("smoke ok: rendered {} frames viewport={}x{}", self.frames, size.x, size.y);
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.smoke_frames > 0 {
            // egui 默认按需重绘；验收要连续帧，主动请求下一帧
            ui.ctx().request_repaint();
        }
    }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let smoke_frames = args
        .iter()
        .find_map(|a| {
            a.strip_prefix("--smoke-frames=")
                .and_then(|v| v.parse::<usize>().ok())
        })
        .unwrap_or(0);
    let open_settings = args.iter().any(|a| a == "--open-settings");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([1100.0, 700.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Jita",
        options,
        Box::new(move |_cc| Ok(Box::new(JitaApp::new(smoke_frames, open_settings)))),
    )
}
