//! M5 原生桌面窗口（eframe + wgpu，docs/05 / 09）。
//!
//! `cargo build -p harness-client --bin jita-client` 产出真正的原生窗口二进制；
//! 运行需要 X11/Wayland 图形环境。UI 布局复用 `ui::render`（三栏 248/760/368），
//! 与无窗口布局 pass 用的是同一套代码。
//!
//! 点击产生的 `ClientCommand` 由 `ClientNode` 经 iroh 直连发给 driver/热备，
//! 这里先收集到本地 pending 队列（窗口运行时再接异步节点连接）。

use eframe::egui;
use harness_client::{
    ClientCommand, SessionSummary,
    ui::{AppState, ReplicaStatus, render},
};

struct JitaApp {
    state: AppState,
    pending: Vec<ClientCommand>,
}

impl JitaApp {
    fn new() -> Self {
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
            ..Default::default()
        };
        Self { state, pending: Vec::new() }
    }
}

impl eframe::App for JitaApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // 同一套三栏布局，原生窗口与无窗口验收共用；render 收 &mut Ui
        self.pending.extend(render(ui, &self.state));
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
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([1100.0, 700.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Jita",
        options,
        Box::new(|_cc| Ok(Box::new(JitaApp::new()))),
    )
}
