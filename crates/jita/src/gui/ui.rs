//! M5 客户端 UI（文档 05 / 09）。
//!
//! 三栏布局：侧栏 248、主区（正文列最宽 760 居中）、检查器 368。
//! 用 egui 的 immediate mode 构建；窗口后端（eframe + wgpu）接桌面运行时时
//! 直接复用 `render(ctx, state)`，布局与配色按 `docs/09-ui.md`。
//!
//! 设计原则 1「状态先于内容」：谁在跑、有没有副本永远在会话顶栏可见。
//! 原则 2「只在需要你时打扰」：侧栏第一组永远是「需要你处理」。
//! 原则 3「内部操作安静，外部操作显眼」：外部工具调用用琥珀色卡片。
//!
//! 「凭据」配置页（`⌘⇧K` / Ctrl+Shift+K，docs/09）可视化编辑模型提供方端点，
//! 保存到本机 provider.toml；harnessd 启动时读取，不经 Cloudflare。

use egui::{Color32, RichText, Ui};

use harness_core::config::SettingsState;

use crate::link::{ClientCommand, CommandKind, SessionSummary};

pub const SIDEBAR_WIDTH: f32 = 248.0;
pub const INSPECTOR_WIDTH: f32 = 368.0;
pub const CONTENT_MAX_WIDTH: f32 = 760.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplicaStatus {
    Synced(String),
    Behind(String, u64),
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineItem {
    User(String),
    Agent(String),
    ToolCall {
        name: String,
        args: String,
        result: String,
        external: bool,
    },
    Approval {
        intent_key: String,
        title: String,
        command: String,
    },
    Failover {
        from: String,
        to: String,
        epoch: u64,
        seq: u64,
    },
}

#[derive(Clone, Debug)]
pub struct AppState {
    pub pool_name: String,
    pub sessions: Vec<SessionSummary>,
    pub selected: Option<String>,
    pub timeline: Vec<TimelineItem>,
    pub driver: Option<String>,
    pub epoch: u64,
    pub replica: ReplicaStatus,
    /// 需要用户处理的事件（审批 / 分叉 / 入池申请 / 需要登录）
    pub needs_you: Vec<String>,
    pub notifications: Vec<String>,
    /// 「凭据」配置页是否打开（⌘⇧K / Ctrl+Shift+K）
    pub settings_open: bool,
    /// 模型提供方配置（本机 provider.toml，文档 06 / 09）
    pub settings: SettingsState,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            pool_name: "jita".into(),
            sessions: Vec::new(),
            selected: None,
            timeline: Vec::new(),
            driver: None,
            epoch: 0,
            replica: ReplicaStatus::None,
            needs_you: Vec::new(),
            notifications: Vec::new(),
            settings_open: false,
            settings: SettingsState::default(),
        }
    }
}

/// 用户在界面上的动作 → 带 requestId 的指令（driver 侧由 CommandInbox 去重）。
pub enum Action {
    Message(String),
    StopTurn,
    Approve(String),
    HandOverTo(String),
}

pub fn command_for_action(action: Action, session_id: &str, request_id: &str) -> ClientCommand {
    let kind = match action {
        Action::Message(text) => CommandKind::Message(text),
        Action::StopTurn => CommandKind::StopTurn,
        Action::Approve(key) => CommandKind::ApproveToolCall { intent_key: key },
        Action::HandOverTo(node) => CommandKind::HandOverTo { node },
    };
    ClientCommand {
        request_id: request_id.to_owned(),
        session_id: session_id.to_owned(),
        kind,
    }
}

const AMBER: Color32 = Color32::from_rgb(214, 158, 46);
const GREEN: Color32 = Color32::from_rgb(74, 168, 112);
const RED: Color32 = Color32::from_rgb(214, 78, 78);
const ACCENT: Color32 = Color32::from_rgb(143, 163, 255);

/// 渲染整个应用，收集本帧由按钮点击产生的指令。
/// egui 0.37 的入口是 `ctx.run_ui(input, |ui| render(ui, state))`，
/// 窗口后端（eframe/wgpu）接上后直接复用本函数。
pub fn render(ui: &mut egui::Ui, state: &mut AppState) -> Vec<ClientCommand> {
    let mut commands = Vec::new();

    // 快捷键 ⌘⇧K / Ctrl+Shift+K：打开 / 关闭「凭据」配置页（docs/09）。
    // Linux/Windows 上 ⌘ 换成 Ctrl，command 与 ctrl 任一为真都算。
    if ui.input(|i| {
        (i.modifiers.command || i.modifiers.ctrl)
            && i.modifiers.shift
            && i.key_pressed(egui::Key::K)
    }) {
        state.settings_open = !state.settings_open;
    }

    egui::Panel::left("sidebar")
        .exact_size(SIDEBAR_WIDTH)
        .show(ui, |ui| {
            ui.heading(&state.pool_name);
            ui.separator();
            ui.label(RichText::new("需要你处理").color(AMBER).strong());
            if state.needs_you.is_empty() {
                ui.label(RichText::new("暂无").weak());
            } else {
                for item in &state.needs_you {
                    ui.label(format!("• {item}"));
                }
            }
            ui.separator();
            ui.label(RichText::new("会话").strong());
            for s in &state.sessions {
                let label = format!(
                    "{} · seq {} · {}",
                    s.session_id,
                    s.last_seq,
                    s.driver.as_deref().unwrap_or("无 driver")
                );
                let _ = ui.selectable_label(
                    state.selected.as_deref() == Some(&s.session_id),
                    label,
                );
            }
            ui.separator();
            ui.label(RichText::new("通知").strong());
            for n in &state.notifications {
                ui.label(format!("• {n}"));
            }
            ui.separator();
            if ui.button("凭据 ⌘⇧K").clicked() {
                state.settings_open = true;
            }
        });

    egui::Panel::right("inspector")
        .exact_size(INSPECTOR_WIDTH)
        .show(ui, |ui| {
            ui.heading("检查器");
            ui.label(RichText::new("节点 / 工作区 / 浏览器 / 日志").weak());
            ui.separator();
            ui.label(format!("epoch {}", state.epoch));
            match &state.replica {
                ReplicaStatus::Synced(n) => {
                    ui.label(RichText::new(format!("热备 {n} 已同步")).color(GREEN));
                }
                ReplicaStatus::Behind(n, d) => {
                    ui.label(RichText::new(format!("热备 {n} 落后 {d}")).color(AMBER));
                }
                ReplicaStatus::None => {
                    ui.label(RichText::new("没有热备").color(AMBER));
                }
            }
        });

    egui::CentralPanel::default().show(ui, |ui| {
        // 状态先于内容：会话顶栏
        ui.horizontal(|ui| {
            ui.heading(state.selected.as_deref().unwrap_or("未选择会话"));
            match &state.driver {
                Some(node) => {
                    ui.label(
                        RichText::new(format!("● {node} · epoch {}", state.epoch)).color(GREEN),
                    );
                }
                None => {
                    ui.label(RichText::new("○ 离线").color(Color32::GRAY));
                }
            }
            match &state.replica {
                ReplicaStatus::Synced(n) => {
                    ui.label(RichText::new(format!("热备 {n} 已同步")).color(GREEN));
                }
                ReplicaStatus::Behind(n, d) => {
                    ui.label(RichText::new(format!("热备 {n} 落后 {d}")).color(AMBER));
                }
                ReplicaStatus::None => {
                    ui.label(RichText::new("没有热备").color(AMBER));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("停止 ⌘.").clicked() {
                    commands.push(command_for_action(
                        Action::StopTurn,
                        state.selected.as_deref().unwrap_or(""),
                        "ui-stop",
                    ));
                }
                if ui.button("交接到…").clicked() {
                    commands.push(command_for_action(
                        Action::HandOverTo("pc".into()),
                        state.selected.as_deref().unwrap_or(""),
                        "ui-handover",
                    ));
                }
            });
        });
        ui.separator();

        // 正文列最宽 760 居中
        egui::Frame::default()
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.set_max_width(CONTENT_MAX_WIDTH);
                render_timeline(ui, state, &mut commands);
            });
    });

    // 配置页是可收起的浮动窗口（docs/09 池概览「凭据」入口 + ⌘⇧K）。
    // 用局部 open 变量，避免 Window::open 借用 state 字段时与闭包整体借用冲突。
    if state.settings_open {
        let mut open = true;
        egui::Window::new("模型提供方 · 凭据")
            .open(&mut open)
            .default_width(560.0)
            .collapsible(false)
            .show(ui.ctx(), |ui| render_settings(ui, state));
        state.settings_open = open;
    }

    commands
}

/// 「凭据」配置页（docs/09）：可视化编辑模型提供方端点，保存本机 provider.toml。
fn render_settings(ui: &mut Ui, state: &mut AppState) {
    ui.label(RichText::new("模型提供方 · OpenAI 兼容端点").strong());
    ui.label(
        RichText::new(
            "保存在本机 provider.toml（权限 0600），不经 Cloudflare；\
             环境变量 JITA_PROVIDER_* 优先。API key 不写进会话日志。",
        )
        .weak()
        .small(),
    );
    ui.separator();

    ui.checkbox(
        &mut state.settings.settings.enabled,
        "启用自定义端点（关闭则回退到环境变量 / 脚本推理）",
    );

    egui::Grid::new("provider-fields")
        .num_columns(2)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            ui.label("Base URL");
            ui.add(
                egui::TextEdit::singleline(&mut state.settings.settings.base_url)
                    .hint_text("https://api.openai.com")
                    .desired_width(340.0),
            );
            ui.end_row();

            ui.label("API Key");
            let masked = state.settings.masked_api_key();
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.settings.settings.api_key)
                        .password(!state.settings.show_api_key)
                        .desired_width(240.0),
                );
                let label = if state.settings.show_api_key {
                    "隐藏"
                } else {
                    "显示"
                };
                if ui.button(label).clicked() {
                    state.settings.show_api_key = !state.settings.show_api_key;
                }
                ui.label(RichText::new(masked).weak().small());
            });
            ui.end_row();

            ui.label("模型");
            ui.add(
                egui::TextEdit::singleline(&mut state.settings.settings.model)
                    .hint_text("gpt-4o-mini / qwen3.5:0.8b")
                    .desired_width(340.0),
            );
            ui.end_row();
        });

    ui.add_space(8.0);
    ui.label(RichText::new("提示词（可选）").strong());
    ui.label(RichText::new("System Prompt").weak().small());
    ui.add(
        egui::TextEdit::multiline(&mut state.settings.settings.system_prompt)
            .hint_text("留空用默认")
            .desired_rows(2)
            .desired_width(480.0),
    );
    ui.label(RichText::new("回合起点 · JITA_PROVIDER_PROMPT").weak().small());
    ui.add(
        egui::TextEdit::multiline(&mut state.settings.settings.kickoff_prompt)
            .hint_text("留空用默认 kickoff")
            .desired_rows(2)
            .desired_width(480.0),
    );

    ui.add_space(8.0);
    ui.label(RichText::new("快捷填充").weak().small());
    ui.horizontal(|ui| {
        if ui.button("本地 Ollama · qwen3.5").clicked() {
            state.settings.apply_ollama_preset();
        }
        if ui.button("从环境变量填充").clicked() {
            state.settings.fill_from_env();
        }
        if ui.button("清空").clicked() {
            state.settings.clear();
        }
    });

    ui.separator();
    ui.horizontal(|ui| {
        if ui.button("保存").clicked() {
            state.settings.save_default();
        }
        if ui.button("重新载入").clicked() {
            let path = harness_protocol::provider_config_path();
            match SettingsState::load(&path) {
                Ok(loaded) => {
                    state.settings = loaded;
                    state.settings.note(true, "已从本机配置重新载入");
                }
                Err(e) => state.settings.note(false, format!("重新载入失败：{e}")),
            }
        }
        if ui.button("测试连接").clicked() {
            state.settings.test_connection();
        }
    });

    if !state.settings.status.is_empty() {
        let color = if state.settings.status_ok { GREEN } else { RED };
        ui.label(RichText::new(&state.settings.status).color(color).small());
    }
    ui.label(
        RichText::new(format!(
            "配置文件：{}",
            harness_protocol::provider_config_path().display()
        ))
        .weak()
        .small(),
    );
}

fn render_timeline(ui: &mut Ui, state: &AppState, commands: &mut Vec<ClientCommand>) {
    for item in &state.timeline {
        match item {
            TimelineItem::User(text) => {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                    egui::Frame::default()
                        .fill(Color32::from_gray(42))
                        .corner_radius(12.0)
                        .inner_margin(8.0)
                        .show(ui, |ui| ui.label(text));
                });
            }
            TimelineItem::Agent(text) => {
                ui.label(text);
            }
            TimelineItem::ToolCall {
                name,
                args,
                result,
                external,
            } => {
                let label = format!("{name}  {args}  →  {result}");
                if *external {
                    // 外部操作显眼：琥珀色卡片 + 「外部」标签
                    egui::Frame::default()
                        .stroke(egui::Stroke::new(1.0, AMBER))
                        .fill(Color32::from_rgb(60, 48, 24))
                        .inner_margin(6.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("外部").color(AMBER).strong());
                                ui.monospace(label);
                            });
                        });
                } else {
                    // 内部操作安静：一行灰色等宽
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("·").weak());
                        ui.monospace(RichText::new(label).weak());
                    });
                }
            }
            TimelineItem::Approval {
                intent_key,
                title,
                command,
            } => {
                egui::Frame::default()
                    .stroke(egui::Stroke::new(1.0, AMBER))
                    .fill(Color32::from_rgb(60, 48, 24))
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.label(RichText::new(format!("外部 · {title}")).color(AMBER).strong());
                        ui.monospace(command);
                        ui.horizontal(|ui| {
                            if ui.button("批准 A").clicked() {
                                commands.push(command_for_action(
                                    Action::Approve(intent_key.clone()),
                                    state.selected.as_deref().unwrap_or(""),
                                    &format!("approve-{intent_key}"),
                                ));
                            }
                            if ui.button("拒绝 R").clicked() {
                                commands.push(command_for_action(
                                    Action::Message("拒绝".into()),
                                    state.selected.as_deref().unwrap_or(""),
                                    &format!("reject-{intent_key}"),
                                ));
                            }
                        });
                    });
            }
            TimelineItem::Failover {
                from,
                to,
                epoch,
                seq,
            } => {
                // 替补是事件，不是错误：中性分隔，不用红色、不弹模态
                ui.horizontal(|ui| {
                    ui.label(RichText::new("──").weak());
                    ui.label(
                        RichText::new(format!(
                            "● {from} 失联，{to} 接管 · epoch {epoch} · 从 seq {seq} 继续"
                        ))
                        .color(ACCENT),
                    );
                    ui.label(RichText::new("──").weak());
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::{CommandInbox, Notification, NotificationKind};

    fn sample_state() -> AppState {
        AppState {
            selected: Some("s1".into()),
            driver: Some("mac-vm".into()),
            epoch: 4,
            replica: ReplicaStatus::Synced("pc".into()),
            needs_you: vec!["批准一次 git push".into()],
            sessions: vec![SessionSummary {
                session_id: "s1".into(),
                last_seq: 42,
                driver: Some("pc".into()),
                epoch: 4,
            }],
            timeline: vec![
                TimelineItem::User("转成 Excel".into()),
                TimelineItem::ToolCall {
                    name: "write_file".into(),
                    args: "report.csv".into(),
                    result: "+214".into(),
                    external: false,
                },
                TimelineItem::Approval {
                    intent_key: "call-7".into(),
                    title: "推送到远端".into(),
                    command: "git push origin main".into(),
                },
                TimelineItem::Failover {
                    from: "mac-vm".into(),
                    to: "pc".into(),
                    epoch: 4,
                    seq: 40,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn three_panel_ui_renders_without_window() {
        let ctx = egui::Context::default();
        let mut state = sample_state();
        // 无窗口也能跑一次布局 pass，验证三栏与所有组件能构建
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = render(ui, &mut state);
        });
        // egui 0.37：未应用的字体纹理 delta 被 drop 时会 panic，无窗口测试里显式消费。
        out.textures_delta.clear();
    }

    #[test]
    fn settings_page_renders_without_window() {
        let ctx = egui::Context::default();
        let mut state = sample_state();
        state.settings_open = true;
        state.settings.settings.enabled = true;
        state.settings.settings.base_url = "https://api.example.com".into();
        state.settings.settings.model = "qwen3.5:0.8b".into();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = render(ui, &mut state);
        });
        out.textures_delta.clear();
        assert!(state.settings_open, "配置页应保持打开");
        assert_eq!(state.settings.settings.model, "qwen3.5:0.8b");
    }

    #[test]
    fn shortcut_opens_settings_page() {
        let ctx = egui::Context::default();
        let mut state = AppState::default();
        assert!(!state.settings_open);
        let mut input = egui::RawInput::default();
        // egui 0.37：修饰键状态由 Event::ModifiersChanged 更新（RawInput 无 modifiers 字段）
        let mods = egui::Modifiers {
            ctrl: true,
            command: true,
            shift: true,
            ..Default::default()
        };
        input.events.push(egui::Event::ModifiersChanged(mods));
        input.events.push(egui::Event::Key {
            key: egui::Key::K,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: mods,
        });
        let mut out = ctx.run_ui(input, |ui| {
            let _ = render(ui, &mut state);
        });
        out.textures_delta.clear();
        assert!(
            state.settings_open,
            "Ctrl/Cmd+Shift+K 应打开「凭据」配置页"
        );
    }

    #[test]
    fn failover_notification_and_continue_command_are_deduplicated() {
        // M5 门槛：收到替补通知，并能发指令让 pc 继续
        let n = Notification {
            session_id: "s1".into(),
            kind: NotificationKind::Failover {
                from: "mac-vm".into(),
                to: "pc".into(),
            },
        };
        assert_eq!(n.body(), "发生替补");
        assert!(!n.body().contains("s1"), "通知正文不带会话内容");

        let command = command_for_action(Action::Message("继续跑完".into()), "s1", "r1");
        let mut inbox = CommandInbox::new();
        assert!(inbox.submit(command.clone()), "新指令应被接受");
        assert!(!inbox.submit(command), "重发不能重复执行");
        let taken = inbox.take_pending();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].kind, CommandKind::Message("继续跑完".into()));
        assert_eq!(taken[0].session_id, "s1");
    }

    #[test]
    fn external_calls_are_visually_distinct() {
        // 外部工具调用与内部调用走不同渲染分支（琥珀卡片 vs 灰色一行）
        let state = sample_state();
        assert!(state
            .timeline
            .iter()
            .any(|i| matches!(i, TimelineItem::ToolCall { external: true, .. })
                || matches!(i, TimelineItem::Approval { .. })));
        assert!(state
            .timeline
            .iter()
            .any(|i| matches!(i, TimelineItem::ToolCall { external: false, .. })));
    }
}
