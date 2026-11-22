//! 视图：状态带 / 会话轨道 / 时间线 / 细节抽屉 / composer / 浮层。
//! 组件样式只从 `theme` 取值。

use iced::widget::{
    button, checkbox, column, container, row, scrollable, stack, text, text_input, Space,
};
use iced::{Alignment, Element, Length};

use crate::gui::node::TimelineRow;
use crate::gui::state::{Message, Overlay, SettingsTab, State};
use crate::gui::theme::{self, c, fs, sp, *};

pub fn view(state: &State) -> Element<'_, Message> {
    // 左侧轨道贯穿整个内容高度；composer 只属于右侧主区域。
    // 设置是弹窗（两栏，Codex/ChatGPT 风格），覆盖在会话页之上。
    let base: Element<'_, Message> = column![
        status_band(state),
        row![
            rail(state),
            column![
                row![main_area(state), drawer(state)]
                    .height(Length::Fill)
                    .spacing(0),
                mention_bar(state),
                composer(state),
            ]
            .width(Length::Fill)
            .height(Length::Fill),
        ]
        .height(Length::Fill)
        .spacing(0),
    ]
    .spacing(0)
    .into();

    match state.overlay {
        Overlay::None => base,
        Overlay::Settings => {
            let card = settings_card(state);
            overlay(base, card)
        }
        Overlay::AgentSelect => {
            let card = agent_select_card(state);
            overlay(base, card)
        }
    }
}

fn overlay<'a>(base: Element<'a, Message>, card: Element<'a, Message>) -> Element<'a, Message> {
    let scrim = container(card)
        .width(Length::Fill)
        .height(Length::Fill)
        .center(Length::Fill)
        .style(scrim_style);
    stack![base, iced::widget::mouse_area(scrim).on_press(Message::CloseOverlay)].into()
}

fn scrim_style(_theme: &iced::Theme) -> container::Style {
    theme::scrim()
}

fn status_band(state: &State) -> Element<'_, Message> {
    let dot = text("●").size(fs::SMALL).color(if state.running() {
        c::OK
    } else {
        c::TEXT_3
    });
    // 顶栏只放用户关心的：节点/池状态、模型、agent、新会话。
    // epoch 是内部一致性概念，放细节抽屉，不占顶栏。
    let node_label = if state.cloud.snapshot.mode == "multi" {
        format!("本机 · {}", state.cloud.snapshot.node)
    } else {
        "本机 · 单机".to_owned()
    };
    let node_label = if state.running() {
        format!("{node_label} · 运行中")
    } else {
        node_label
    };
    let label = text(node_label).size(fs::SMALL).color(c::TEXT_2);

    let mut band_row = row![dot, label].spacing(sp::S2).align_y(Alignment::Center);
    if let Some(hint) = &state.chord_hint {
        band_row = band_row.push(
            text(format!("{hint} …"))
                .size(fs::META)
                .color(c::ACCENT),
        );
    }
    band_row = band_row.push(Space::new().width(Length::Fill));
    band_row = band_row.push(
        text(if state.configured() {
            format!("模型 · {}", state.settings.settings.model)
        } else {
            "脚本模式 · 未配置模型".into()
        })
        .size(fs::META)
        .color(c::TEXT_3),
    );
    band_row = band_row.push(
        button(text("去配置").size(fs::META))
            .on_press(Message::OpenSettings)
            .style(ghost_button)
            .padding([sp::S1, sp::S2]),
    );
    // 顶栏芯片（文档 09/13）：连不上 coordinator 时琥珀提示，单机不显示
    if state.cloud.snapshot.mode == "multi" {
        band_row = band_row.push(
            text(if state.cloud.snapshot.healthy {
                "coordinator 已连接"
            } else {
                "coordinator 不可达 · 不能替补，外部操作暂停"
            })
            .size(fs::META)
            .color(if state.cloud.snapshot.healthy {
                c::TEXT_2
            } else {
                c::WARN
            }),
        );
    }
    // agent 芯片（文档 15）：当前 agent + 切换入口
    let agent_name = state
        .agent()
        .map(|a| a.name.as_str())
        .unwrap_or(&state.agent_id);
    band_row = band_row.push(
        button(text(agent_name).size(fs::META))
            .on_press(Message::OpenAgentSelect)
            .style(outline_button)
            .padding([sp::S1, sp::S2]),
    );
    band_row = band_row.push(
        button(text("＋ 新会话").size(fs::SMALL))
            .on_press(Message::OpenNewSession)
            .style(primary_button)
            .padding([sp::S1, sp::S3]),
    );

    container(band_row.spacing(sp::S2).align_y(Alignment::Center))
        .width(Length::Fill)
        .padding([sp::S2, sp::S4])
        .style(band_style)
        .into()
}

fn band_style(_theme: &iced::Theme) -> container::Style {
    theme::band()
}

fn rail(state: &State) -> Element<'_, Message> {
    let mut col = column![
        text("会话").size(fs::META).color(c::TEXT_3),
        Space::new().height(sp::S2),
    ]
    .spacing(sp::S1)
    .align_x(Alignment::Center);

    if state.sessions.is_empty() {
        col = col.push(text("·").size(fs::SMALL).color(c::TEXT_3));
    }
    for (i, s) in state.sessions.iter().enumerate() {
        let selected = Some(&s.session_id) == state.selected.as_ref();
        let dot = text(if selected { "●" } else { "○" })
            .size(fs::TITLE)
            .color(if selected { c::ACCENT } else { c::TEXT_3 });
        col = col.push(
            button(
                row![dot, text(format!("{}", i + 1)).size(fs::META).color(c::TEXT_2)]
                    .spacing(sp::S1)
                    .align_y(Alignment::Center),
            )
            .on_press(Message::SelectSession(s.session_id.clone()))
            .style(if selected { outline_button } else { ghost_button })
            .padding([sp::S1, sp::S2])
            .width(Length::Fill),
        );
    }
    // 设置入口固定在轨道底部：不用记快捷键也能找到
    col = col.push(Space::new().height(Length::Fill));
    // 固定图标、固定语义：再点一次 toggle 返回，但标签不变（返回由页头/Esc 表达）
    col = col.push(
        button(
            container(
                text("⚙")
                    .font(iced::Font::with_name("Noto Sans Symbols"))
                    .size(14)
                    .color(c::TEXT_2),
            )
            .width(Length::Fill)
            .center_x(Length::Fill),
        )
        .on_press(Message::OpenSettings)
        .style(ghost_button)
        .padding([sp::S1, sp::S2])
        .width(Length::Fill),
    );
    container(col.height(Length::Fill))
        .width(56)
        .height(Length::Fill)
        .padding([sp::S3, sp::S1])
        .style(rail_style)
        .into()
}

fn rail_style(_theme: &iced::Theme) -> container::Style {
    theme::rail()
}

fn main_area(state: &State) -> Element<'_, Message> {
    let mut col = column![]
        .spacing(sp::S3)
        .padding([sp::S5, sp::S6])
        .max_width(760.0);
    if state.new_session_open {
        col = col.push(new_session_inline(state));
    }
    if state.selected.is_none() {
        col = col.push(empty_state(state));
    } else {
        for row in &state.timeline {
            col = col.push(timeline_row(row));
        }
    }
    if let Some(notice) = &state.notice {
        col = col.push(
            container(text(notice).size(fs::META).color(c::TEXT_2))
                .padding([sp::S1, sp::S2])
                .style(card_style),
        );
    }
    container(
        container(scrollable(col).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(window_style)
    .into()
}

fn window_style(_theme: &iced::Theme) -> container::Style {
    theme::window()
}
fn card_style(_theme: &iced::Theme) -> container::Style {
    theme::card()
}

fn empty_state(state: &State) -> Element<'_, Message> {
    let hint = if state.sessions.is_empty() {
        "还没有会话。让 agent 做点什么，或者先把模型配上。"
    } else {
        "选一个会话，或在下方直接下指令。"
    };
    column![
        text("让 agent 做点什么").size(fs::DISPLAY).color(c::TEXT_1),
        text(hint).size(fs::BODY).color(c::TEXT_2),
        Space::new().height(sp::S3),
        row![
            button(text(format!("新建会话 {}", state.keys.label("session.new"))).size(fs::SMALL))
                .on_press(Message::OpenNewSession)
                .style(primary_button)
                .padding([sp::S2, sp::S4]),
            button(text(format!("设置 {}", state.keys.label("settings.open"))).size(fs::SMALL))
                .on_press(Message::OpenSettings)
                .style(outline_button)
                .padding([sp::S2, sp::S4]),
            button(text("本机状态").size(fs::SMALL))
                .on_press(Message::Noop)
                .style(ghost_button)
                .padding([sp::S2, sp::S4]),
        ]
        .spacing(sp::S2),
        Space::new().height(sp::S5),
        text("单机 · 断网也能用 · 会话内容只在本机")
            .size(fs::META)
            .color(c::TEXT_3),
    ]
    .spacing(sp::S2)
    .max_width(560.0)
    .into()
}

fn timeline_row(item: &TimelineRow) -> Element<'_, Message> {
    match item {
        TimelineRow::User(t) => row![
            Space::new().width(Length::Fill),
            container(text(t).size(fs::BODY).color(c::TEXT_1))
                .padding([sp::S2, sp::S3])
                .style(bubble_style)
        ]
        .width(Length::Fill)
        .into(),
        TimelineRow::Agent(t) => text(t).size(fs::BODY).color(c::TEXT_1).into(),
        TimelineRow::Tool {
            name,
            args,
            result,
            external,
            ..
        } => {
            let line = text(format!("· {} {} → {}", name, args, result))
                .size(fs::SMALL)
                .font(iced::Font::MONOSPACE)
                .color(if *external { c::WARN } else { c::TEXT_2 });
            if *external {
                container(
                    row![
                        text("外部").size(fs::META).color(c::WARN),
                        line,
                        Space::new().width(Length::Fill),
                        button(text("A 批准").size(fs::META))
                            .on_press(Message::Approve)
                            .style(outline_button),
                        button(text("R 拒绝").size(fs::META))
                            .on_press(Message::Reject)
                            .style(danger_button),
                    ]
                    .spacing(sp::S2)
                    .align_y(Alignment::Center),
                )
                .padding([sp::S2, sp::S3])
                .style(approval_style)
                .into()
            } else {
                line.into()
            }
        }
        TimelineRow::Checkpoint { seq, workspace } => {
            separator(format!("检查点 seq {seq} · 工作区 {}", short_hash(workspace)))
        }
        TimelineRow::Epoch { seq, epoch } => {
            separator(format!("epoch → {epoch} · 从 seq {seq} 继续"))
        }
        TimelineRow::Permission {
            status,
            action,
            resource,
        } => {
            let mut r = row![
                text(format!("权限 · {status}"))
                    .size(fs::META)
                    .color(c::WARN),
                text(format!("{action} · {resource}"))
                    .size(fs::SMALL)
                    .color(c::TEXT_1),
                Space::new().width(Length::Fill),
            ]
            .spacing(sp::S2)
            .align_y(Alignment::Center);
            if status == "待批准" {
                // 文档 15 阶段 G：点「总是允许」把规则持久化，重跑任务即放行
                r = r.push(
                    button(text("总是允许").size(fs::META))
                        .on_press(Message::PermissionAlways {
                            action: action.clone(),
                            resource: resource.clone(),
                        })
                        .style(outline_button),
                );
            }
            container(r)
                .width(Length::Fill)
                .padding([sp::S2, sp::S3])
                .style(approval_style)
                .into()
        }
        TimelineRow::Todo(items) => {
            let mut col = column![text("待办").size(fs::SMALL).color(c::TEXT_2)].spacing(sp::S1);
            for (status, content) in items {
                let mark = match status.as_str() {
                    "completed" => "☑",
                    "in_progress" => "◐",
                    "cancelled" => "⊘",
                    _ => "☐",
                };
                col = col.push(
                    row![
                        text(mark).size(fs::SMALL).color(c::ACCENT),
                        text(content).size(fs::SMALL).color(c::TEXT_1),
                    ]
                    .spacing(sp::S2),
                );
            }
            container(col)
                .width(Length::Fill)
                .padding([sp::S2, sp::S3])
                .style(card_style)
                .into()
        }
        TimelineRow::Hook(t) => text(format!("hooks · {t}"))
            .size(fs::META)
            .color(c::TEXT_3)
            .into(),
        TimelineRow::Instruction(t) | TimelineRow::Notice(t) => {
            text(t).size(fs::META).color(c::TEXT_3).into()
        }
    }
}

fn bubble_style(_theme: &iced::Theme) -> container::Style {
    theme::bubble()
}
fn approval_style(_theme: &iced::Theme) -> container::Style {
    theme::approval_card()
}

fn separator(label: String) -> Element<'static, Message> {
    row![
        Space::new().width(Length::Fill),
        text("──").size(fs::META).color(c::TEXT_3),
        container(text(label).size(fs::META).color(c::TEXT_2))
            .padding([sp::S1, sp::S3])
            .style(card_style),
        text("──").size(fs::META).color(c::TEXT_3),
        Space::new().width(Length::Fill),
    ]
    .align_y(Alignment::Center)
    .into()
}

fn short_hash(s: &str) -> String {
    s.chars().take(10).collect()
}

fn drawer(state: &State) -> Element<'_, Message> {
    if !state.inspector_open {
        return Space::new().width(0).into();
    }
    let checkpoints = state
        .timeline
        .iter()
        .filter(|r| matches!(r, TimelineRow::Checkpoint { .. }))
        .count();
    container(
        column![
            text("细节").size(fs::TITLE).color(c::TEXT_1),
            text("节点").size(fs::META).color(c::TEXT_3),
            text("本机 · 单机").size(fs::SMALL).color(c::TEXT_2),
            text(format!("检查点 {}", checkpoints))
                .size(fs::SMALL)
                .color(c::TEXT_2),
            text(format!("记录 {} 行", state.timeline.len()))
                .size(fs::SMALL)
                .color(c::TEXT_2),
            Space::new().height(sp::S3),
            text(format!("{} 收起", state.keys.label("inspector.toggle"))).size(fs::META).color(c::TEXT_3),
        ]
        .spacing(sp::S2),
    )
    .width(280)
    .height(Length::Fill)
    .padding(sp::S4)
    .style(card_style)
    .into()
}

/// 文档 15 阶段 F：@ 提及补全条（hidden 主 agent 不进补全，Tab 选中第一个）。
fn mention_bar(state: &State) -> Element<'_, Message> {
    if state.mentions.is_empty() {
        return Space::new().height(0).into();
    }
    let mut r = row![text("@ 提及 · Tab 选中").size(fs::META).color(c::TEXT_3)]
        .spacing(sp::S2)
        .align_y(Alignment::Center);
    for m in &state.mentions {
        r = r.push(
            button(text(m).size(fs::META))
                .on_press(Message::PickMention(m.clone()))
                .style(outline_button)
                .padding([sp::S1, sp::S2]),
        );
    }
    container(r)
        .width(Length::Fill)
        .padding([sp::S1, sp::S4])
        .style(band_style)
        .into()
}

fn composer(state: &State) -> Element<'_, Message> {
    let placeholder = if state.slash_hint {
        "/new · /stop · /settings"
    } else {
        "给 agent 下一条指令…（⏎ 发送）"
    };
    let value = state.draft.as_str();
    container(
        row![
            text_input(placeholder, value)
                .id("composer")
                .on_input(Message::Draft)
                .on_submit(Message::Submit)
                .size(fs::BODY)
                .padding([sp::S2, sp::S3])
                .style(composer_input),
            button(text("发送 ⏎").size(fs::SMALL))
                .on_press(Message::Submit)
                .style(primary_button)
                .padding([sp::S2, sp::S4]),
            button(text("停止").size(fs::SMALL))
                .on_press(Message::StopTurn)
                .style(outline_button)
                .padding([sp::S2, sp::S3]),
        ]
        .spacing(sp::S2)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([sp::S3, sp::S4])
    .style(band_style)
    .into()
}

fn field<'a>(
    label: &'a str,
    value: &'a str,
    placeholder: &'a str,
    on_input: impl Fn(String) -> Message + 'a,
    secret: bool,
    submit: Option<Message>,
) -> Element<'a, Message> {
    let mut input = text_input(placeholder, value)
        .on_input(on_input)
        .on_submit_maybe(submit)
        .size(fs::BODY)
        .padding([sp::S2, sp::S3])
        .style(field_input);
    if secret {
        input = input.secure(true);
    }
    column![
        text(label).size(fs::SMALL).color(c::TEXT_2),
        Space::new().height(sp::S1),
        input,
    ]
    .spacing(0)
    .into()
}

fn overlay_card<'a>(title: &'a str, content: Element<'a, Message>) -> Element<'a, Message> {
    container(
        column![
            row![
                text(title).size(fs::TITLE).color(c::TEXT_1),
                Space::new().width(Length::Fill),
                button(text("Esc 关闭").size(fs::META))
                    .on_press(Message::CloseOverlay)
                    .style(ghost_button),
            ]
            .align_y(Alignment::Center),
            Space::new().height(sp::S4),
            content,
        ]
        .spacing(sp::S2),
    )
    .width(560)
    .padding(sp::S5)
    .style(card_style)
    .into()
}

/// 新建会话：内联在主区域顶部（非弹窗），标题/目录/创建一行完成。
/// 主流 agent（opencode / Claude Code / ChatGPT）都不弹模态窗。
fn new_session_inline(state: &State) -> Element<'_, Message> {
    container(
        column![
            row![
                text("新建会话").size(fs::BODY).color(c::TEXT_1),
                Space::new().width(Length::Fill),
                button(text("取消 Esc").size(fs::META))
                    .on_press(Message::CloseOverlay)
                    .style(ghost_button),
            ]
            .align_y(Alignment::Center),
            field(
                "会话标题",
                &state.new_title,
                "例如：整理周报",
                Message::NewTitle,
                false,
                Some(Message::CreateSession),
            ),
            field(
                "工作目录",
                &state.new_workspace,
                "默认 ~/jita/ws/<标题>",
                Message::NewWorkspace,
                false,
                Some(Message::CreateSession),
            ),
            row![
                Space::new().width(Length::Fill),
                button(text("创建并选中 ⏎").size(fs::SMALL))
                    .on_press(Message::CreateSession)
                    .style(primary_button)
                    .padding([sp::S2, sp::S4]),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(sp::S2),
    )
    .width(Length::Fill)
    .padding(sp::S4)
    .style(card_style)
    .into()
}

fn settings_section(state: &State) -> Element<'_, Message> {
    let s = &state.settings;
    let content = column![
        text("模型提供方").size(fs::DISPLAY).color(c::TEXT_1),
        text("本机端点、模型与提示词；保存在 provider.toml（0600）")
            .size(fs::SMALL)
            .color(c::TEXT_2),
        Space::new().height(sp::S3),
        row![
            checkbox(s.settings.enabled).on_toggle(Message::SettingsEnabled),
            text("启用自定义端点").size(fs::BODY).color(c::TEXT_1),
            Space::new().width(Length::Fill),
            text(format!("生效来源：{}", state.config_source))
                .size(fs::META)
                .color(c::TEXT_2),
        ]
        .align_y(Alignment::Center),
        Space::new().height(sp::S3),
        field(
            "Base URL",
            &s.settings.base_url,
            "https://api.openai.com",
            Message::SettingsBaseUrl,
            false,
            None,
        ),
        Space::new().height(sp::S3),
        field(
            "API Key",
            &s.settings.api_key,
            "留空表示不需要",
            Message::SettingsApiKey,
            !s.show_api_key,
            None,
        ),
        Space::new().height(sp::S3),
        field(
            "模型",
            &s.settings.model,
            "qwen3.5:0.8b",
            Message::SettingsModel,
            false,
            None,
        ),
        Space::new().height(sp::S3),
        field(
            "System Prompt",
            &s.settings.system_prompt,
            "可选",
            Message::SettingsSystem,
            false,
            None,
        ),
        Space::new().height(sp::S3),
        field(
            "回合起点",
            &s.settings.kickoff_prompt,
            "可选",
            Message::SettingsKickoff,
            false,
            None,
        ),
        Space::new().height(sp::S4),
        row![
            button(text("本地 Ollama · qwen3.5").size(fs::META))
                .on_press(Message::SettingsPreset)
                .style(outline_button)
                .padding([sp::S1, sp::S2]),
            button(text("从环境变量填充").size(fs::META))
                .on_press(Message::SettingsFromEnv)
                .style(outline_button)
                .padding([sp::S1, sp::S2]),
            button(text(if s.show_api_key { "隐藏" } else { "显示" }).size(fs::META))
                .on_press(Message::SettingsToggleKey)
                .style(outline_button)
                .padding([sp::S1, sp::S2]),
        ]
        .spacing(sp::S2),
        Space::new().height(sp::S3),
        row![
            button(text("保存").size(fs::BODY))
                .on_press(Message::SettingsSave)
                .style(primary_button)
                .padding([sp::S2, sp::S4]),
            button(text("重新载入").size(fs::BODY))
                .on_press(Message::SettingsReload)
                .style(outline_button)
                .padding([sp::S2, sp::S4]),
            button(text("测试连接").size(fs::BODY))
                .on_press(Message::SettingsTest)
                .style(outline_button)
                .padding([sp::S2, sp::S4]),
        ]
        .spacing(sp::S2),
        text(if s.status.is_empty() {
            "保存在本机 provider.toml（0600），不经 Cloudflare；环境变量优先"
                .to_owned()
        } else {
            s.status.clone()
        })
        .size(fs::META)
        .color(if s.status_ok { c::OK } else { c::DANGER }),
    ]
    .spacing(sp::S1);
    content.into()
}

/// 设置页（主区域，不再用浮层）：模型提供方 + 多机 · Cloudflare 同页。
/// 设置弹窗：左侧分类 + 搜索，右侧详情（Codex/ChatGPT 风格）。
fn settings_card(state: &State) -> Element<'_, Message> {
    let tabs = [
        (SettingsTab::Provider, "模型提供方", "本机端点、模型与提示词"),
        (SettingsTab::Cloud, "多机 · Cloudflare", "coordinator、部署与节点池"),
        (SettingsTab::Shortcuts, "快捷键", "Zed 风格 keymap.json"),
        (SettingsTab::About, "关于", "版本与本机路径"),
    ];
    let query = state.settings_search.trim().to_lowercase();

    let mut left = column![
        row![
            text("设置").size(fs::DISPLAY).color(c::TEXT_1),
            Space::new().width(Length::Fill),
            button(text("×").size(fs::DISPLAY).color(c::TEXT_2))
                .on_press(Message::CloseSettings)
                .style(ghost_button)
                .padding([sp::S1, sp::S2]),
        ]
        .align_y(Alignment::Center),
        text_input("搜索设置…", &state.settings_search)
            .on_input(Message::SettingsSearch)
            .size(fs::SMALL)
            .padding([sp::S2, sp::S3])
            .style(field_input),
    ]
    .spacing(sp::S3)
    .padding(sp::S5)
    .width(280);

    for (tab, label, desc) in tabs {
        if !query.is_empty()
            && !label.to_lowercase().contains(&query)
            && !desc.to_lowercase().contains(&query)
        {
            continue;
        }
        let active = state.settings_tab == tab;
        left = left.push(
            button(
                column![
                    text(label)
                        .size(fs::BODY)
                        .color(if active { c::ACCENT } else { c::TEXT_1 }),
                    text(desc).size(fs::SMALL).color(c::TEXT_3),
                ]
                .spacing(0),
            )
            .on_press(Message::SettingsTab(tab))
            .style(if active { outline_button } else { ghost_button })
            .padding([sp::S3, sp::S3])
            .width(Length::Fill),
        );
    }

    // 左栏底部固定 Cloudflare 入口：不用切到「多机」分类也能跳转
    left = left.push(Space::new().height(Length::Fill));
    left = left
        .push(
            button(text("打开 Cloudflare 控制台").size(fs::SMALL).color(c::TEXT_2))
                .on_press(Message::CloudOpenDashboard)
                .style(ghost_button)
                .padding([sp::S1, sp::S2])
                .width(Length::Fill),
        )
        .push(
            button(text("创建 API Token").size(fs::SMALL).color(c::TEXT_2))
                .on_press(Message::CloudOpenTokenPage)
                .style(ghost_button)
                .padding([sp::S1, sp::S2])
                .width(Length::Fill),
        )
        .height(Length::Fill);

    let right: Element<'_, Message> = match state.settings_tab {
        SettingsTab::Provider => settings_section(state),
        SettingsTab::Cloud => multi_node_section(state),
        SettingsTab::Shortcuts => shortcuts_section(state),
        SettingsTab::About => about_section(state),
    };
    let right = container(scrollable(right).height(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(sp::S5);

    container(
        row![
            container(left)
                .width(280)
                .height(Length::Fill)
                .style(rail_style),
            right,
        ]
        .height(Length::Fill),
    )
    .width(1000)
    .height(700)
    .style(card_style)
    .into()
}

/// 快捷键分类：keymap 路径、错误/冲突、按动作列出 chord/context/来源。
fn shortcuts_section(state: &State) -> Element<'_, Message> {
    let mut col = column![
        row![
            text("快捷键").size(fs::DISPLAY).color(c::TEXT_1),
            Space::new().width(Length::Fill),
            button(text("打开 keymap.json").size(fs::META))
                .on_press(Message::OpenKeymap)
                .style(outline_button)
                .padding([sp::S1, sp::S2]),
        ]
        .align_y(Alignment::Center),
        text(format!(
            "Zed 风格：{}（JSON 数组；context / 空格分隔 chord / null 禁用 / linux|macos|windows 平台块）",
            crate::gui::keys::KeyMap::path().display()
        ))
        .size(fs::META)
        .color(c::TEXT_3),
    ]
    .spacing(sp::S2);

    if let Some(err) = &state.keys.error {
        col = col.push(text(err).size(fs::META).color(c::DANGER));
    }
    if !state.keys.unknown_actions.is_empty() {
        col = col.push(
            text(format!("未知 action：{}", state.keys.unknown_actions.join(", ")))
                .size(fs::META)
                .color(c::DANGER),
        );
    }
    if !state.keys.unknown_contexts.is_empty() {
        col = col.push(
            text(format!(
                "未知 context：{}（支持 Global / Sessions / Settings / Overlay）",
                state.keys.unknown_contexts.join(", ")
            ))
            .size(fs::META)
            .color(c::DANGER),
        );
    }
    let conflicts = state.keys.conflicts();
    if !conflicts.is_empty() {
        let name = |i: usize| {
            state
                .keys
                .rules
                .get(i)
                .map(|r| {
                    let act = r
                        .action
                        .as_deref()
                        .and_then(crate::gui::keys::action)
                        .map(|a| a.description)
                        .unwrap_or("禁用");
                    format!("{act} ({})", r.chord.label())
                })
                .unwrap_or_default()
        };
        let list = conflicts
            .iter()
            .map(|c| format!("{} ↔ {}", name(c.first), name(c.second)))
            .collect::<Vec<_>>()
            .join("；");
        col = col.push(
            text(format!("⚠ 快捷键冲突：{list}"))
                .size(fs::META)
                .color(c::DANGER),
        );
    }

    let disabled: Vec<_> = state
        .keys
        .rules
        .iter()
        .filter(|r| r.action.is_none())
        .collect();
    if !disabled.is_empty() {
        col = col.push(Space::new().height(sp::S2));
        col = col.push(text("已禁用（null）").size(fs::SMALL).color(c::TEXT_2));
        for r in disabled {
            col = col.push(
                row![
                    text(r.chord.label()).size(fs::META).color(c::TEXT_2),
                    Space::new().width(Length::Fill),
                    text(r.context_label()).size(fs::META).color(c::TEXT_3),
                ]
                .align_y(Alignment::Center),
            );
        }
    }

    for (group, actions) in crate::gui::keys::grouped_actions() {
        col = col.push(Space::new().height(sp::S2));
        col = col.push(text(group).size(fs::SMALL).color(c::TEXT_2));
        for a in actions {
            let rules = state.keys.rules_for(a.id);
            let mut line = row![
                text(a.description).size(fs::SMALL).color(c::TEXT_1),
                Space::new().width(Length::Fill),
            ]
            .align_y(Alignment::Center);
            if rules.is_empty() {
                line = line.push(text("未绑定").size(fs::META).color(c::TEXT_3));
            } else if a.id == "session.select_digit" {
                line = line.push(text("Alt+1 … Alt+9").size(fs::META).color(c::TEXT_2));
            } else {
                let mut seen = std::collections::BTreeSet::new();
                let mut labels = Vec::new();
                for rule in rules.iter().rev() {
                    if rule.action.is_none() {
                        continue;
                    }
                    let key = (rule.chord.label(), rule.context_label());
                    if !seen.insert(key.clone()) {
                        continue;
                    }
                    let src = if rule.source == crate::gui::keys::Source::User {
                        "用户"
                    } else {
                        "默认"
                    };
                    let disabled = state.keys.is_disabled(rule);
                    labels.push(format!(
                        "{} [{}] {}{}",
                        key.0,
                        key.1,
                        src,
                        if disabled { " · 已禁用" } else { "" }
                    ));
                }
                if labels.is_empty() {
                    line = line.push(text("未绑定").size(fs::META).color(c::TEXT_3));
                } else {
                    line = line.push(
                        text(labels.join("  /  "))
                            .size(fs::META)
                            .color(c::TEXT_2),
                    );
                }
            }
            col = col.push(line);
        }
    }

    col.into()
}

/// 关于分类：版本与本机路径。
fn about_section(state: &State) -> Element<'_, Message> {
    column![
        text("关于").size(fs::DISPLAY).color(c::TEXT_1),
        text("Jita · 设备 agent 环境池的本机节点与客户端")
            .size(fs::META)
            .color(c::TEXT_2),
        Space::new().height(sp::S3),
        text(format!("版本 {}", env!("CARGO_PKG_VERSION")))
            .size(fs::SMALL)
            .color(c::TEXT_1),
        Space::new().height(sp::S2),
        text("本机路径").size(fs::SMALL).color(c::TEXT_2),
        text(format!(
            "provider.toml：{}",
            jita_protocol::provider_config_path().display()
        ))
        .size(fs::META)
        .color(c::TEXT_3),
        text(format!(
            "keymap.json：{}",
            crate::gui::keys::KeyMap::path().display()
        ))
        .size(fs::META)
        .color(c::TEXT_3),
        text(format!("会话目录：{}", state.node.dir.display()))
            .size(fs::META)
            .color(c::TEXT_3),
        Space::new().height(sp::S2),
        text("单机、离线可用；会话内容只在本机。")
            .size(fs::META)
            .color(c::TEXT_2),
    ]
    .spacing(sp::S2)
    .into()
}

fn multi_node_section(state: &State) -> Element<'_, Message> {
    let cloud = &state.cloud;
    let snap = &cloud.snapshot;
    let mut col = column![
        text("多机 · Cloudflare").size(fs::DISPLAY).color(c::TEXT_1),
        text("单机已完整可用，多机才需要 Cloudflare；部署 coordinator 后热备约 30 秒接管。")
            .size(fs::SMALL)
            .color(c::TEXT_2),
    ]
    .spacing(sp::S3);

    if snap.mode != "multi" {
        // 未配置（单机）
        // —— Token（部署与销毁共用，不保存）——
        col = col.push(Space::new().height(sp::S2));
        col = col.push(field(
            "Cloudflare API Token",
            &cloud.token,
            "只在本次部署/销毁使用，不会保存",
            Message::CloudToken,
            !cloud.show_token,
            None,
        ));
        col = col.push(
            row![
                button(text(if cloud.show_token { "隐藏" } else { "显示" }).size(fs::META))
                    .on_press(Message::CloudToggleToken)
                    .style(ghost_button),
                Space::new().width(Length::Fill),
                button(text("部署到我的 Cloudflare").size(fs::BODY))
                    .on_press_maybe(if cloud.busy {
                        None
                    } else {
                        Some(Message::CloudDeploy)
                    })
                    .style(primary_button)
                    .padding([sp::S2, sp::S4]),
            ]
            .align_y(Alignment::Center),
        );

        // —— 权限与准备（最小清单，不要求用户读文档）——
        col = col.push(
            text("准备（一次性）：Token 权限只需 Account · Workers Scripts · Edit；填 Account ID 即可；账号内需先启用 workers.dev 子域")
                .size(fs::META)
                .color(c::TEXT_3),
        );
        col = col.push(
            row![
                button(text("打开 Cloudflare 控制台").size(fs::META))
                    .on_press(Message::CloudOpenDashboard)
                    .style(ghost_button),
                button(text("创建 API Token").size(fs::META))
                    .on_press(Message::CloudOpenTokenPage)
                    .style(ghost_button),
                text("dash.cloudflare.com")
                    .size(fs::META)
                    .color(c::TEXT_3),
            ]
            .spacing(sp::S2)
            .align_y(Alignment::Center),
        );

        // —— 高级配置项（开发版必须填 worker 包目录）——
        col = col.push(
            button(
                text(if cloud.advanced {
                    "收起配置项"
                } else {
                    "展开配置项（Account / Worker / 包目录）"
                })
                .size(fs::META),
            )
            .on_press(Message::CloudToggleAdvanced)
            .style(ghost_button),
        );
        if cloud.advanced {
            col = col.push(field(
                "Account ID（可留空自动探测）",
                &cloud.account_id,
                "32 位十六进制",
                Message::CloudAccountId,
                false,
                None,
            ));
            col = col.push(field(
                "Worker 名称",
                &cloud.worker_name,
                "jita-coordinator",
                Message::CloudWorkerName,
                false,
                None,
            ));
            col = col.push(field(
                "Worker 包目录（开发版必需）",
                &cloud.bundle,
                "含 index.js + index_bg.wasm 的目录",
                Message::CloudBundle,
                false,
                None,
            ));
            col = col.push(
                text("发布版已嵌入 worker 包可留空；开发版填 worker-build 产物目录")
                    .size(fs::META)
                    .color(c::TEXT_3),
            );
            col = col.push(field(
                "API 地址（本地模拟时改）",
                &cloud.api_base,
                "https://api.cloudflare.com/client/v4",
                Message::CloudApiBase,
                false,
                None,
            ));
        }

        // —— 销毁（二次确认）——
        col = col.push(Space::new().height(sp::S2));
        if cloud.destroy_confirm {
            col = col.push(
                text("确认销毁？会删除 Cloudflare 上的 Worker，不可恢复")
                    .size(fs::SMALL)
                    .color(c::DANGER),
            );
            col = col.push(
                row![
                    button(text("取消").size(fs::SMALL))
                        .on_press(Message::CloudDestroyCancel)
                        .style(outline_button)
                        .padding([sp::S2, sp::S3]),
                    Space::new().width(Length::Fill),
                    button(text("确认销毁").size(fs::SMALL))
                        .on_press(Message::CloudDestroyConfirm)
                        .style(danger_button)
                        .padding([sp::S2, sp::S3]),
                ]
                .align_y(Alignment::Center),
            );
        } else {
            col = col.push(
                row![
                    Space::new().width(Length::Fill),
                    button(text("销毁 coordinator（删除 Worker）").size(fs::META))
                        .on_press_maybe(if cloud.busy {
                            None
                        } else {
                            Some(Message::CloudDestroyRequest)
                        })
                        .style(danger_button)
                        .padding([sp::S2, sp::S3]),
                ]
                .align_y(Alignment::Center),
            );
        }

        // —— 加入已有池 ——
        col = col.push(Space::new().height(sp::S3));
        col = col.push(text("已有 coordinator？").size(fs::SMALL).color(c::TEXT_2));
        col = col.push(field(
            "地址",
            &cloud.join_url,
            "https://jita-coordinator.<子域>.workers.dev",
            Message::CloudJoinUrl,
            false,
            None,
        ));
        col = col.push(
            row![
                Space::new().width(Length::Fill),
                button(text("加入已有的池").size(fs::BODY))
                    .on_press(Message::CloudJoin)
                    .style(outline_button)
                    .padding([sp::S2, sp::S4]),
            ]
            .align_y(Alignment::Center),
        );
        col = col.push(
            text("加入后需老节点在客户端核对配对码并批准")
                .size(fs::META)
                .color(c::TEXT_3),
        );
    } else {
        // 已连接 / 异常
        if !snap.healthy {
            col = col.push(
                container(
                    text("coordinator 不可达 · 不能替补，外部操作暂停")
                        .size(fs::SMALL)
                        .color(c::WARN),
                )
                .padding([sp::S2, sp::S3])
                .style(approval_style),
            );
        }
        for (label, value) in [
            ("地址", snap.url.as_str()),
            ("池", snap.pool_id.as_str()),
            ("本机节点", snap.node.as_str()),
            ("仲裁者", "Cloudflare"),
        ] {
            col = col.push(
                row![
                    text(label).size(fs::META).color(c::TEXT_3),
                    Space::new().width(Length::Fill),
                    text(value).size(fs::SMALL).color(c::TEXT_1),
                ]
                .align_y(Alignment::Center),
            );
        }
        col = col.push(Space::new().height(sp::S2));
        col = col.push(
            text(format!("名册 {} 台节点", snap.nodes.len()))
                .size(fs::SMALL)
                .color(c::TEXT_2),
        );
        for n in &snap.nodes {
            col = col.push(
                row![
                    text("●").size(fs::META).color(c::OK),
                    text(n).size(fs::SMALL).color(c::TEXT_1),
                ]
                .spacing(sp::S2),
            );
        }
        col = col.push(Space::new().height(sp::S3));
        col = col.push(
            row![
                button(text("测试连接").size(fs::SMALL))
                    .on_press(Message::CloudTest)
                    .style(outline_button)
                    .padding([sp::S2, sp::S3]),
                Space::new().width(Length::Fill),
                button(text("断开（退回单机）").size(fs::SMALL))
                    .on_press(Message::CloudDisconnect)
                    .style(danger_button)
                    .padding([sp::S2, sp::S3]),
            ]
            .align_y(Alignment::Center),
        );

        // —— 销毁 Worker（彻底清理；断开只删本地配置）——
        col = col.push(Space::new().height(sp::S3));
        col = col.push(text("彻底清理（可选）").size(fs::SMALL).color(c::TEXT_2));
        col = col.push(field(
            "Cloudflare API Token（销毁 Worker 用，不保存）",
            &cloud.token,
            "仅在销毁时使用",
            Message::CloudToken,
            !cloud.show_token,
            None,
        ));
        if cloud.destroy_confirm {
            col = col.push(
                text("确认销毁？会删除 Cloudflare 上的 Worker，不可恢复")
                    .size(fs::SMALL)
                    .color(c::DANGER),
            );
            col = col.push(
                row![
                    button(text("取消").size(fs::SMALL))
                        .on_press(Message::CloudDestroyCancel)
                        .style(outline_button)
                        .padding([sp::S2, sp::S3]),
                    Space::new().width(Length::Fill),
                    button(text("确认销毁").size(fs::SMALL))
                        .on_press(Message::CloudDestroyConfirm)
                        .style(danger_button)
                        .padding([sp::S2, sp::S3]),
                ]
                .align_y(Alignment::Center),
            );
        } else {
            col = col.push(
                row![
                    Space::new().width(Length::Fill),
                    button(text("销毁 coordinator（删除 Worker）").size(fs::META))
                        .on_press_maybe(if cloud.busy {
                            None
                        } else {
                            Some(Message::CloudDestroyRequest)
                        })
                        .style(danger_button)
                        .padding([sp::S2, sp::S3]),
                ]
                .align_y(Alignment::Center),
            );
        }
    }

    if !cloud.note.is_empty() {
        col = col.push(text(&cloud.note).size(fs::META).color(c::TEXT_2));
    }
    if cloud.busy {
        col = col.push(text("处理中…").size(fs::META).color(c::ACCENT));
    }
    col.into()
}

/// agent 选择浮层（文档 15）：主 agent 可切换，子 agent 用 @ 提及。
fn agent_select_card(state: &State) -> Element<'_, Message> {
    let mut col = column![
        text("选择 agent").size(fs::BODY).color(c::TEXT_1),
        text(format!("{} 打开此页；子 agent 也可以在输入框里用 @general / @explore 提及。", state.keys.label("agent.select")))
            .size(fs::META)
            .color(c::TEXT_2),
        Space::new().height(sp::S3),
    ]
    .spacing(sp::S2);

    for agent in state.agent_registry.selectable() {
        let selected = agent.id == state.agent_id;
        col = col.push(
            container(
                row![
                    text(if selected { "●" } else { "○" })
                        .size(fs::SMALL)
                        .color(if selected { c::ACCENT } else { c::TEXT_3 }),
                    column![
                        text(&agent.name).size(fs::SMALL).color(c::TEXT_1),
                        text(&agent.description).size(fs::META).color(c::TEXT_2),
                    ]
                    .spacing(sp::S1),
                ]
                .spacing(sp::S2)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding([sp::S2, sp::S3])
            .style(card_style),
        );
        // 用一整行按钮覆盖卡片，键盘/鼠标都可达
        col = col.push(
            button(text(format!("切换到 {}", agent.name)).size(fs::META))
                .on_press(Message::SelectAgent(agent.id.clone()))
                .style(if selected { primary_button } else { outline_button })
                .width(Length::Fill)
                .padding([sp::S1, sp::S2]),
        );
    }
    col = col.push(Space::new().height(sp::S2));
    col = col.push(
        text(format!(
            "共 {} 个可选 agent，{} 个隐藏/子 agent（不出现在切换列表）",
            state.agent_registry.selectable().len(),
            state
                .agent_registry
                .all()
                .iter()
                .filter(|a| !a.is_selectable())
                .count(),
        ))
        .size(fs::META)
        .color(c::TEXT_3),
    );
    overlay_card("agent", col.into())
}
