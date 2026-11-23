//! 视图：状态带 / 会话轨道 / 时间线 / 细节抽屉 / composer / 浮层。
//! 组件样式只从 `theme` 取值。

use iced::widget::{
    button, checkbox, column, container, row, scrollable, stack, text, text_input, Space,
};
use iced::{alignment, Alignment, Element, Length};

use crate::gui::node::TimelineRow;
use crate::gui::state::{Message, Overlay, SettingsTab, State};
use crate::gui::theme::{self, c, fs, sp, *};
use crate::node::ops::PendingKind;
use jita_protocol::ops::SessionSummary;
use std::collections::HashSet;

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
    // 会话轨道：每项显示标题与运行状态，分组顺序固定为
    // 「需要你处理 / 运行中 / 最近」。分组和缩进都只投影日志里的会话摘要。
    let ordered = ordered_sessions(&state.sessions);
    let pending_count = state.pending.len();
    let running_count = ordered
        .iter()
        .filter(|s| {
            state.is_running(&s.session_id) && state.pending_for(&s.session_id).next().is_none()
        })
        .count();

    let mut body = column![
        row![
            text("会话").size(fs::SMALL).color(c::TEXT_1),
            Space::new().width(Length::Fill),
            text(format!("{}", state.sessions.len()))
                .size(fs::META)
                .color(c::TEXT_3),
        ]
        .align_y(Alignment::Center),
        Space::new().height(sp::S2),
        button(text("＋ 新会话").size(fs::SMALL))
            .on_press(Message::OpenNewSession)
            .style(primary_button)
            .padding([sp::S2, sp::S3])
            .width(Length::Fill),
        Space::new().height(sp::S3),
    ]
    .spacing(sp::S1)
    .width(Length::Fill);

    if state.sessions.is_empty() {
        body = body.push(
            text("还没有会话")
                .size(fs::META)
                .color(c::TEXT_3),
        );
    }

    if pending_count > 0 {
        body = body.push(group_heading("需要你处理", pending_count, c::WARN));
        for session in ordered.iter().filter(|s| {
            state
                .pending_for(&s.session_id)
                .next()
                .is_some()
        }) {
            body = body.push(session_button(state, session));
            for pending in state.pending_for(&session.session_id) {
                body = body.push(
                    button(
                        column![
                            text(truncate(&pending.message, 26))
                                .size(fs::META)
                                .color(c::TEXT_1),
                            text(format!(
                                "{} · seq {}",
                                if pending.kind == PendingKind::Permission {
                                    "待批准"
                                } else {
                                    "需要人查看"
                                },
                                pending.seq
                            ))
                            .size(fs::META)
                            .color(c::TEXT_3),
                        ]
                        .spacing(sp::S1),
                    )
                    .on_press(Message::SelectSession(pending.session_id.clone()))
                    .style(ghost_button)
                    .padding([sp::S1, sp::S2])
                    .width(Length::Fill),
                );
                if pending.kind == PendingKind::Permission {
                    if let Some(intent_key) = &pending.intent_key {
                        body = body.push(
                            row![
                                button(text("A 批准").size(fs::META))
                                    .on_press(Message::DecidePermission {
                                        session_id: pending.session_id.clone(),
                                        intent_key: intent_key.clone(),
                                        action: pending.action.clone(),
                                        resources: pending.resources.clone(),
                                        approve: true,
                                    })
                                    .style(outline_button)
                                    .padding([sp::S1, sp::S2]),
                                button(text("R 拒绝").size(fs::META))
                                    .on_press(Message::DecidePermission {
                                        session_id: pending.session_id.clone(),
                                        intent_key: intent_key.clone(),
                                        action: pending.action.clone(),
                                        resources: pending.resources.clone(),
                                        approve: false,
                                    })
                                    .style(danger_button)
                                    .padding([sp::S1, sp::S2]),
                            ]
                            .spacing(sp::S1)
                            .padding([0.0, sp::S4]),
                        );
                    }
                }
            }
        }
    }

    if running_count > 0 {
        body = body.push(group_heading("运行中", running_count, c::OK));
        for session in ordered.iter().filter(|s| {
            state.is_running(&s.session_id)
                && state.pending_for(&s.session_id).next().is_none()
        }) {
            body = body.push(session_button(state, session));
        }
    }

    let recent: Vec<&SessionSummary> = ordered
        .iter()
        .copied()
        .filter(|s| {
            !state.is_running(&s.session_id)
                && state.pending_for(&s.session_id).next().is_none()
        })
        .collect();
    if !recent.is_empty() {
        body = body.push(group_heading("最近", recent.len(), c::TEXT_3));
        for session in recent {
            body = body.push(session_button(state, session));
        }
    }

    // 底部节点迷你列表与设置入口固定在轨道底部。
    let node_line = if state.cloud.snapshot.mode == "multi" {
        format!(
            "节点 · {} · {} 台",
            state.cloud.snapshot.node,
            state.cloud.snapshot.nodes.len().max(1)
        )
    } else {
        "节点 · 本机 · 单机".to_owned()
    };
    let footer = column![
        Space::new().height(Length::Fill),
        text(node_line).size(fs::META).color(c::TEXT_3),
        Space::new().height(sp::S1),
        button(
            row![
                text("⚙")
                    .font(iced::Font::with_name("Noto Sans Symbols"))
                    .size(14)
                    .color(c::TEXT_2),
                text("设置").size(fs::SMALL).color(c::TEXT_2),
            ]
            .spacing(sp::S2)
            .align_y(Alignment::Center),
        )
        .on_press(Message::OpenSettings)
        .style(ghost_button)
        .padding([sp::S2, sp::S2])
        .width(Length::Fill),
    ]
    .spacing(sp::S1);

    container(
        column![
            scrollable(body.height(Length::Fill)).height(Length::Fill),
            footer,
        ]
        .height(Length::Fill),
    )
    .width(248)
    .height(Length::Fill)
    .padding([sp::S3, sp::S3])
    .style(rail_style)
    .into()
}

fn group_heading(label: &str, count: usize, color: iced::Color) -> Element<'static, Message> {
    container(
        row![
            text(format!("{label} {count}")).size(fs::META).color(color),
            Space::new().width(Length::Fill),
        ]
        .align_y(Alignment::Center),
    )
    .padding([sp::S2, sp::S1])
    .width(Length::Fill)
    .into()
}

/// 顶栏的副本芯片：单机 / 多机时其他节点是热备 / 本回合外部操作没有副本确认。
fn replica_chip(state: &State) -> (String, iced::Color) {
    if state.cloud.snapshot.mode != "multi" {
        return ("单机".to_owned(), c::TEXT_3);
    }
    if state.replica_absent {
        return ("当前没有副本 · 外部操作未经热备确认".to_owned(), c::WARN);
    }
    if state
        .selected
        .as_deref()
        .and_then(jita_protocol::ops::fork_origin)
        .is_some()
    {
        return ("分叉 · 只在本机".to_owned(), c::WARN);
    }
    // 热备 = 池里除当前 driver 以外的节点；本机是热备时标出来
    let me = state.cloud.snapshot.node.as_str();
    let driver = state.driver.as_deref().unwrap_or(me);
    let others: Vec<String> = state
        .cloud
        .snapshot
        .nodes
        .iter()
        .filter(|n| n.as_str() != driver)
        .map(|n| if n == me { format!("{n}（本机）") } else { n.clone() })
        .collect();
    if others.is_empty() {
        ("多机 · 没有热备".to_owned(), c::TEXT_3)
    } else {
        (format!("多机 · 热备 {}", others.join("、")), c::TEXT_3)
    }
}

fn session_button<'a>(state: &'a State, session: &'a SessionSummary) -> Element<'a, Message> {
    let selected = state.selected.as_deref() == Some(session.session_id.as_str());
    let pending = state.pending_for(&session.session_id).next().is_some();
    let running = state.is_running(&session.session_id);
    let stopping = state.is_stopping(&session.session_id);
    let dot_color = if pending {
        c::WARN
    } else if stopping || running {
        c::OK
    } else if selected {
        c::ACCENT
    } else {
        c::TEXT_3
    };
    let forked = jita_protocol::ops::fork_origin(&session.session_id).is_some()
        && session.parent.is_some();
    let status = if stopping {
        "正在停止…"
    } else if running {
        "运行中"
    } else if pending {
        "需要你处理"
    } else if forked {
        "分叉 · 丢弃还是继续由你决定"
    } else {
        "最近"
    };
    let indent = if session.parent.is_some() {
        sp::S4
    } else {
        sp::S2
    };
    button(
        row![
            text(if selected { "●" } else { "○" })
                .size(fs::SMALL)
                .color(dot_color),
            column![
                text(truncate(&session.title, 24))
                    .size(fs::SMALL)
                    .color(if selected { c::TEXT_1 } else { c::TEXT_2 }),
                text(status).size(fs::META).color(if pending || forked {
                    c::WARN
                } else {
                    c::TEXT_3
                }),
            ]
            .spacing(0)
            .width(Length::Fill),
        ]
        .spacing(sp::S2)
        .align_y(Alignment::Center),
    )
    .on_press(Message::SelectSession(session.session_id.clone()))
    .style(if selected {
        outline_button
    } else {
        ghost_button
    })
    .padding([sp::S1, sp::S1])
    .padding([sp::S1, indent])
    .width(Length::Fill)
    .into()
}

fn ordered_sessions(sessions: &[SessionSummary]) -> Vec<&SessionSummary> {
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    let mut roots: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| {
            s.parent
                .as_deref()
                .is_none_or(|parent| !sessions.iter().any(|p| p.session_id == parent))
        })
        .collect();
    roots.sort_by_key(|s| std::cmp::Reverse(s.last_seq));
    for root in roots {
        push_session_tree(root, sessions, &mut seen, &mut ordered);
    }
    // 父会话不在当前列表里的孤儿也要显示出来。
    for session in sessions {
        push_session_tree(session, sessions, &mut seen, &mut ordered);
    }
    ordered
}

fn push_session_tree<'a>(
    session: &'a SessionSummary,
    all: &'a [SessionSummary],
    seen: &mut HashSet<&'a str>,
    ordered: &mut Vec<&'a SessionSummary>,
) {
    if !seen.insert(session.session_id.as_str()) {
        return;
    }
    ordered.push(session);
    let mut children: Vec<&SessionSummary> = all
        .iter()
        .filter(|s| s.parent.as_deref() == Some(session.session_id.as_str()))
        .collect();
    children.sort_by_key(|s| std::cmp::Reverse(s.last_seq));
    for child in children {
        push_session_tree(child, all, seen, ordered);
    }
}

fn rail_style(_theme: &iced::Theme) -> container::Style {
    theme::rail()
}

fn main_area(state: &State) -> Element<'_, Message> {
    let mut page = column![].width(Length::Fill).height(Length::Fill);
    if state.selected.is_some() {
        page = page.push(session_header(state));
    }

    let mut content = column![].spacing(sp::S3).max_width(760.0);
    if state.new_session_open {
        // 表单出现时不再显示空状态，避免两个首屏动作互相重复。
        content = content.push(new_session_inline(state));
    }
    if state.selected.is_none() && !state.new_session_open {
        content = content.push(empty_state(state));
    }
    for row in &state.timeline {
        content = content.push(timeline_row(row));
    }
    if let Some(notice) = &state.notice {
        content = content.push(
            container(text(notice).size(fs::META).color(c::TEXT_2))
                .padding([sp::S1, sp::S2])
                .style(card_style),
        );
    }

    page.push(
        container(
            container(
                scrollable(content.padding([sp::S5, sp::S6])).height(Length::Fill),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(window_style),
    )
    .into()
}

fn session_header(state: &State) -> Element<'_, Message> {
    let session = state
        .selected
        .as_deref()
        .and_then(|id| state.session(id));
    let title = session
        .map(|s| s.title.clone())
        .or_else(|| state.selected.clone())
        .unwrap_or_default();
    let driver = state
        .driver
        .clone()
        .filter(|_| state.cloud.snapshot.mode == "multi")
        .or_else(|| session.and_then(|s| s.driver.clone()).filter(|d| d != "local"))
        .unwrap_or_else(|| {
            if state.cloud.snapshot.mode == "multi" && !state.cloud.snapshot.node.is_empty() {
                state.cloud.snapshot.node.clone()
            } else {
                "本机".to_owned()
            }
        });
    let epoch = state.selected_epoch();
    let (replica, replica_color) = replica_chip(state);

    let mut top = row![
        text(title).size(fs::TITLE).color(c::TEXT_1),
        chip(format!("{driver} · epoch {epoch}"), c::ACCENT),
        chip(replica, replica_color),
    ]
    .spacing(sp::S2)
    .align_y(Alignment::Center);
    if let Some(reason) = &state.degraded {
        top = top.push(chip(format!("模型降级 · {reason}"), c::WARN));
    }
    if let Some(reason) = &state.external_paused {
        top = top.push(chip(reason.clone(), c::WARN));
    }
    top = top.push(Space::new().width(Length::Fill));
    // 分叉会话：继续就直接发消息；不要了就丢弃（日志移到 discarded/，可找回）
    if session.is_some_and(|s| s.parent.is_some())
        && jita_protocol::ops::fork_origin(state.selected.as_deref().unwrap_or_default()).is_some()
    {
        top = top.push(
            button(text("丢弃分叉").size(fs::SMALL))
                .on_press(Message::DiscardFork)
                .style(outline_button)
                .padding([sp::S1, sp::S3]),
        );
    }

    let stopping = state.stopping();
    let running = state.running();
    let can_stop = running && !stopping;
    let stop_label = if stopping { "正在停止…" } else { "停止 Ctrl+." };
    top = top.push(
        button(text(stop_label).size(fs::SMALL))
            .on_press_maybe(can_stop.then_some(Message::StopTurn))
            .style(if can_stop {
                outline_button
            } else {
                disabled_button
            })
            .padding([sp::S1, sp::S3]),
    );

    let metrics = format!(
        "任务总耗时 {} · 模型往返 {} · 工具调用 {}",
        format_duration(state.metrics.task_duration_ms),
        state.metrics.model_round_trips,
        state.metrics.tool_calls,
    );
    let content = column![top, text(metrics).size(fs::META).color(c::TEXT_3)]
        .spacing(sp::S1)
        .max_width(760.0);
    container(
        container(content)
            .width(Length::Fill)
            .center_x(Length::Fill),
    )
    .width(Length::Fill)
    .padding([sp::S3, sp::S6])
    .style(band_style)
    .into()
}

fn chip(label: String, color: iced::Color) -> Element<'static, Message> {
    container(text(label).size(fs::META).color(color))
        .padding([sp::S1, sp::S2])
        .style(card_style)
        .into()
}

fn format_duration(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1_000)
    } else if ms >= 1_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        format!("{ms}ms")
    }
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

/// 时间线里换 epoch 的一行：说清楚是谁、为什么接手（文档 02 第 5 步「S 已由 pc 接管」）。
fn epoch_label(
    seq: u64,
    epoch: u64,
    driver: &Option<String>,
    takeover_from: &Option<String>,
    claimed_from: &Option<String>,
) -> String {
    match (driver, takeover_from, claimed_from) {
        (Some(d), Some(from), _) => {
            format!("{from} 失联 · 已由 {d} 接管 · 从 seq {seq} 继续（epoch {epoch}）")
        }
        (Some(d), None, Some(from)) => {
            format!("{d} 接手（上一回合在 {from}）· 从 seq {seq} 继续（epoch {epoch}）")
        }
        (Some(d), None, None) => format!("由 {d} 驱动 · 从 seq {seq} 继续（epoch {epoch}）"),
        _ => format!("epoch → {epoch} · 从 seq {seq} 继续"),
    }
}

fn timeline_row(item: &TimelineRow) -> Element<'_, Message> {
    match item {
        TimelineRow::User(t) => container(
            container(text(t).size(fs::BODY).color(c::TEXT_1))
                .max_width(560.0)
                .padding([sp::S2, sp::S3])
                .style(bubble_style),
        )
        .width(Length::Fill)
        .align_x(alignment::Horizontal::Right)
        .into(),
        TimelineRow::Agent(t) => text(t).size(fs::BODY).color(c::TEXT_1).into(),
        TimelineRow::Tool {
            name,
            args,
            result,
            external,
            error_kind,
            ..
        } => {
            let line = text(format!("· {} {} → {}", name, args, result))
                .size(fs::SMALL)
                .font(iced::Font::MONOSPACE)
                .color(if error_kind.is_some() {
                    c::WARN
                } else if *external {
                    c::WARN
                } else {
                    c::TEXT_2
                });
            if *external && error_kind.is_none() {
                row![
                    text("外部").size(fs::META).color(c::WARN),
                    line,
                ]
                .spacing(sp::S2)
                .align_y(Alignment::Center)
                .into()
            } else {
                line.into()
            }
        }
        TimelineRow::Checkpoint { seq, workspace } => {
            separator(format!("检查点 seq {seq} · 工作区 {}", short_hash(workspace)))
        }
        TimelineRow::Epoch {
            seq,
            epoch,
            driver,
            takeover_from,
            claimed_from,
            forked,
            fork_discarded,
        } => {
            let line = epoch_label(*seq, *epoch, driver, takeover_from, claimed_from);
            match forked {
                Some(f) if *fork_discarded => column![
                    separator(line),
                    text(format!("当时拆出的分叉会话 {f} 已丢弃（日志在 discarded/ 里）"))
                        .size(fs::SMALL)
                        .color(c::TEXT_3),
                ]
                .spacing(sp::S1)
                .into(),
                // 接手节点上没推出去的旧提交：另存成分叉会话（只在那台机器上），由人决定
                Some(f) => column![
                    separator(line),
                    text(format!(
                        "{} 上没推出去的提交已另存为分叉会话 {f}（在 {} 的侧栏里决定丢弃还是继续）",
                        driver.as_deref().unwrap_or("接手节点"),
                        driver.as_deref().unwrap_or("该节点"),
                    ))
                        .size(fs::SMALL)
                        .color(c::WARN),
                ]
                .spacing(sp::S1)
                .into(),
                None => separator(line),
            }
        }
        TimelineRow::Permission {
            seq,
            session_id,
            status,
            action,
            resource,
            message,
            intent_key,
        } => {
            let pending = status == "待批准" && intent_key.is_some();
            let mut card = column![
                row![
                    text(if pending {
                        format!("外部操作 · 待批准 · seq {seq}")
                    } else {
                        format!("权限 · {status} · seq {seq}")
                    })
                    .size(fs::META)
                    .color(c::WARN),
                    Space::new().width(Length::Fill),
                ]
                .align_y(Alignment::Center),
                text(if message.trim().is_empty() {
                    format!("{action} · {resource}")
                } else {
                    message.clone()
                })
                .size(fs::SMALL)
                .color(c::TEXT_1),
                text(format!("{action} · {resource}"))
                    .size(fs::META)
                    .font(iced::Font::MONOSPACE)
                    .color(c::TEXT_2),
            ]
            .spacing(sp::S1);
            if pending {
                let key = intent_key.clone().unwrap_or_default();
                card = card.push(
                    row![
                        button(text("批准 A").size(fs::META))
                            .on_press(Message::DecidePermission {
                                session_id: session_id.clone(),
                                intent_key: key.clone(),
                                action: action.clone(),
                                resources: vec![resource.clone()],
                                approve: true,
                            })
                            .style(outline_button)
                            .padding([sp::S1, sp::S2]),
                        button(text("拒绝 R").size(fs::META))
                            .on_press(Message::DecidePermission {
                                session_id: session_id.clone(),
                                intent_key: key,
                                action: action.clone(),
                                resources: vec![resource.clone()],
                                approve: false,
                            })
                            .style(danger_button)
                            .padding([sp::S1, sp::S2]),
                        button(text("总是允许").size(fs::META))
                            .on_press(Message::PermissionAlways {
                                action: action.clone(),
                                resource: resource.clone(),
                            })
                            .style(ghost_button)
                            .padding([sp::S1, sp::S2]),
                    ]
                    .spacing(sp::S2),
                );
            }
            container(card)
                .width(Length::Fill)
                .padding([sp::S2, sp::S3])
                .style(approval_style)
                .into()
        }
        TimelineRow::NeedsHuman {
            seq,
            action,
            resource,
            message,
        } => container(
            column![
                text(format!("需要你处理 · seq {seq}"))
                    .size(fs::META)
                    .color(c::WARN),
                text(message).size(fs::SMALL).color(c::TEXT_1),
                text(format!("{action} · {resource}"))
                    .size(fs::META)
                    .font(iced::Font::MONOSPACE)
                    .color(c::TEXT_2),
                text("无人值守时已暂停这一项；打开会话确认后再继续")
                    .size(fs::META)
                    .color(c::TEXT_3),
            ]
            .spacing(sp::S1),
        )
        .width(Length::Fill)
        .padding([sp::S2, sp::S3])
        .style(approval_style)
        .into(),
        TimelineRow::Stopped(label) => separator(label.clone()),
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

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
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
    if state.selected.is_none() {
        // 没有会话时不能发送，也不该露出发送/停止按钮；首屏由空状态给出任务入口。
        return Space::new().height(0).into();
    }
    let placeholder = if state.slash_hint {
        "/new · /stop · /settings"
    } else {
        "给 agent 下一条指令…（⏎ 发送）"
    };
    let value = state.draft.as_str();
    let stopping = state.stopping();
    let running = state.running();
    let can_stop = running && !stopping;
    let stop_label = if stopping { "正在停止…" } else { "停止" };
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
            button(text(stop_label).size(fs::SMALL))
                .on_press_maybe(can_stop.then_some(Message::StopTurn))
                .style(if can_stop {
                    outline_button
                } else {
                    disabled_button
                })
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
    field_impl(label, value, placeholder, on_input, secret, submit, None)
}

fn field_with_id<'a>(
    label: &'a str,
    value: &'a str,
    placeholder: &'a str,
    on_input: impl Fn(String) -> Message + 'a,
    secret: bool,
    submit: Option<Message>,
    id: &'static str,
) -> Element<'a, Message> {
    field_impl(
        label,
        value,
        placeholder,
        on_input,
        secret,
        submit,
        Some(id),
    )
}

fn field_impl<'a>(
    label: &'a str,
    value: &'a str,
    placeholder: &'a str,
    on_input: impl Fn(String) -> Message + 'a,
    secret: bool,
    submit: Option<Message>,
    id: Option<&'static str>,
) -> Element<'a, Message> {
    let mut input = text_input(placeholder, value)
        .on_input(on_input)
        .on_submit_maybe(submit)
        .size(fs::BODY)
        .padding([sp::S2, sp::S3])
        .style(field_input);
    if let Some(id) = id {
        input = input.id(id);
    }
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
            field_with_id(
                "会话标题",
                &state.new_title,
                "例如：整理周报",
                Message::NewTitle,
                false,
                Some(Message::CreateSession),
                "new-session-title",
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
        (SettingsTab::Shortcuts, "快捷键", "平铺按键表与 keymap.conf"),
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

/// 快捷键分类：一张平铺的动作 → 按键表与用户覆盖文件。
fn shortcuts_section(state: &State) -> Element<'_, Message> {
    let mut col = column![
        row![
            text("快捷键").size(fs::DISPLAY).color(c::TEXT_1),
            Space::new().width(Length::Fill),
            button(text("打开 keymap.conf").size(fs::META))
                .on_press(Message::OpenKeymap)
                .style(outline_button)
                .padding([sp::S1, sp::S2]),
        ]
        .align_y(Alignment::Center),
        text(format!(
            "{}（每行一条 动作=按键，# 开头为注释）",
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

    for (group, actions) in crate::gui::keys::grouped_actions() {
        col = col.push(Space::new().height(sp::S2));
        col = col.push(text(group).size(fs::SMALL).color(c::TEXT_2));
        for a in actions {
            let bindings = state.keys.bindings_for(a.id);
            let mut line = row![
                text(a.description).size(fs::SMALL).color(c::TEXT_1),
                Space::new().width(Length::Fill),
            ]
            .align_y(Alignment::Center);
            if bindings.is_empty() {
                line = line.push(text("未绑定").size(fs::META).color(c::TEXT_3));
            } else if a.id == "session.select_digit" {
                line = line.push(text("Alt+1 … Alt+9").size(fs::META).color(c::TEXT_2));
            } else {
                let labels: Vec<String> = bindings
                    .iter()
                    .map(|b| {
                        let src = if b.source == crate::gui::keys::Source::User {
                            "用户"
                        } else {
                            "默认"
                        };
                        format!("{} [{src}]", b.shortcut.label())
                    })
                    .collect();
                line = line.push(
                    text(labels.join("  /  "))
                        .size(fs::META)
                        .color(c::TEXT_2),
                );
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
            "keymap.conf：{}",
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
