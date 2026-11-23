//! 视图：侧栏 / 会话顶栏 / 时间线 / 细节抽屉 / composer / 浮层。
//! 组件样式只从 `theme` 取值。
//!
//! 布局（文档 09）：左侧栏贯穿全高（本机与池状态、新会话、会话分组、节点列表、设置）；
//! 主区只有一个正文列（最宽 760，居中），顶栏、时间线、输入框都对齐到这一列。
//! 每个动作只有一个入口：新会话在侧栏，停止在会话顶栏，模型与 agent 在输入框下方。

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

/// 正文列宽度：顶栏、时间线、输入框共用，保证左边缘对齐。
const COLUMN: f32 = 760.0;

pub fn view(state: &State) -> Element<'_, Message> {
    let base: Element<'_, Message> = row![
        sidebar(state),
        column![
            main_area(state),
            mention_bar(state),
            composer(state),
        ]
        .width(Length::Fill)
        .height(Length::Fill),
        drawer(state),
    ]
    .height(Length::Fill)
    .into();
    let base: Element<'_, Message> = container(base)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(window_style)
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

/// 把内容放进居中的正文列。
fn in_column<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(container(content).max_width(COLUMN).width(Length::Fill))
        .width(Length::Fill)
        .center_x(Length::Fill)
        .into()
}

fn multi(state: &State) -> bool {
    state.cloud.snapshot.mode == "multi"
}

/// 本机名：多机时是名册里的节点名，单机时叫「本机」。
fn me(state: &State) -> &str {
    if multi(state) && !state.cloud.snapshot.node.is_empty() {
        &state.cloud.snapshot.node
    } else {
        "本机"
    }
}

fn dot(color: iced::Color, filled: bool) -> Element<'static, Message> {
    text(if filled { "●" } else { "○" })
        .size(fs::META)
        .color(color)
        .into()
}

fn sidebar(state: &State) -> Element<'_, Message> {
    // 顶部：本机 + 池状态。coordinator 正常时安静，不可达时才说出后果。
    let (pool_label, pool_color) = if !multi(state) {
        ("单机", c::TEXT_3)
    } else if state.cloud.snapshot.healthy {
        ("多机", c::OK)
    } else {
        ("多机 · coordinator 不可达", c::WARN)
    };
    let mut head_row = row![
        text(me(state)).size(fs::TITLE).color(c::TEXT_1),
        Space::new().width(Length::Fill),
    ]
    .spacing(sp::S1)
    .align_y(Alignment::Center);
    // 单机由会话顶栏的灰色「单机」芯片表达，这里不重复
    if multi(state) {
        head_row = head_row
            .push(dot(pool_color, true))
            .push(text(pool_label).size(fs::META).color(c::TEXT_3));
    }
    let mut head = column![head_row].spacing(sp::S1);
    if multi(state) && !state.cloud.snapshot.healthy {
        head = head.push(
            text("不能替补，外部操作暂停")
                .size(fs::META)
                .color(c::WARN),
        );
    }

    let mut body = column![
        head,
        Space::new().height(sp::S2),
        button(
            row![
                text("＋ 新会话").size(fs::SMALL).color(c::TEXT_1),
                Space::new().width(Length::Fill),
                text(state.keys.label("session.new")).size(fs::META).color(c::TEXT_3),
            ]
            .align_y(Alignment::Center),
        )
        .on_press(Message::OpenNewSession)
        .style(outline_button)
        .padding([sp::S2, sp::S3])
        .width(Length::Fill),
    ]
    .spacing(sp::S1)
    .width(Length::Fill);

    // 分组固定为「需要你处理 / 运行中 / 最近」，都只投影日志里的会话摘要。
    let ordered = ordered_sessions(&state.sessions);
    let needs_you = |s: &SessionSummary| {
        state.pending_for(&s.session_id).next().is_some() || is_fork(s)
    };
    let groups: [(&str, Vec<&SessionSummary>); 3] = [
        (
            "需要你处理",
            ordered.iter().copied().filter(|s| needs_you(s)).collect(),
        ),
        (
            "运行中",
            ordered
                .iter()
                .copied()
                .filter(|s| !needs_you(s) && state.is_running(&s.session_id))
                .collect(),
        ),
        (
            "最近",
            ordered
                .iter()
                .copied()
                .filter(|s| !needs_you(s) && !state.is_running(&s.session_id))
                .collect(),
        ),
    ];
    if state.sessions.is_empty() {
        body = body.push(Space::new().height(sp::S3));
        body = body.push(text("还没有会话").size(fs::META).color(c::TEXT_3));
    }
    for (label, sessions) in groups {
        if sessions.is_empty() {
            continue;
        }
        body = body.push(group_heading(label, sessions.len()));
        for session in sessions {
            body = body.push(session_button(state, session));
        }
    }

    // 底部：池里的节点（多机）+ 设置。单机不列节点，顶部已写「单机」。
    let mut footer = column![].spacing(sp::S1);
    if multi(state) {
        for n in &state.cloud.snapshot.nodes {
            let note = if n == &state.cloud.snapshot.node {
                "本机"
            } else {
                ""
            };
            footer = footer.push(
                row![
                    dot(c::OK, n == &state.cloud.snapshot.node),
                    text(n).size(fs::SMALL).color(c::TEXT_2),
                    Space::new().width(Length::Fill),
                    text(note).size(fs::META).color(c::TEXT_3),
                ]
                .spacing(sp::S2)
                .align_y(Alignment::Center)
                .padding([0.0, sp::S2]),
            );
        }
        footer = footer.push(Space::new().height(sp::S2));
    }
    footer = footer.push(
        button(
            row![
                text("⚙")
                    .font(iced::Font::with_name("Noto Sans Symbols"))
                    .size(14)
                    .color(c::TEXT_2),
                text("设置").size(fs::SMALL).color(c::TEXT_2),
                Space::new().width(Length::Fill),
                text(state.keys.label("settings.open")).size(fs::META).color(c::TEXT_3),
            ]
            .spacing(sp::S2)
            .align_y(Alignment::Center),
        )
        .on_press(Message::OpenSettings)
        .style(ghost_button)
        .padding([sp::S2, sp::S2])
        .width(Length::Fill),
    );

    container(
        column![
            scrollable(body).height(Length::Fill),
            footer,
        ]
        .spacing(sp::S2)
        .height(Length::Fill),
    )
    .width(248)
    .height(Length::Fill)
    .padding([sp::S4, sp::S3])
    .style(sidebar_style)
    .into()
}

fn sidebar_style(_theme: &iced::Theme) -> container::Style {
    theme::sidebar()
}

fn group_heading(label: &str, count: usize) -> Element<'static, Message> {
    container(
        row![
            text(label.to_owned()).size(fs::META).color(c::TEXT_3),
            Space::new().width(Length::Fill),
            text(count.to_string()).size(fs::META).color(c::TEXT_3),
        ]
        .align_y(Alignment::Center),
    )
    .padding(iced::Padding {
        top: sp::S4,
        right: sp::S2,
        bottom: sp::S1,
        left: sp::S2,
    })
    .width(Length::Fill)
    .into()
}

fn is_fork(session: &SessionSummary) -> bool {
    session.parent.is_some() && jita_protocol::ops::fork_origin(&session.session_id).is_some()
}

fn selected_is_fork(state: &State) -> bool {
    state
        .selected
        .as_deref()
        .and_then(|id| state.session(id))
        .is_some_and(is_fork)
}

/// 当前会话的 driver：多机时取日志里最新 epoch 屏障记下的节点。
fn driver_name(state: &State) -> String {
    let session = state.selected.as_deref().and_then(|id| state.session(id));
    state
        .driver
        .clone()
        .filter(|_| multi(state))
        .or_else(|| session.and_then(|s| s.driver.clone()).filter(|d| d != "local"))
        .unwrap_or_else(|| me(state).to_owned())
}

/// 副本芯片（文档 09）：灰「单机」/ 「热备 X」/ 琥珀「没有热备」「当前没有副本」「分叉 · 只在本机」。
fn replica_chip(state: &State) -> (String, iced::Color) {
    if !multi(state) {
        return ("单机".to_owned(), c::TEXT_3);
    }
    if selected_is_fork(state) {
        return ("分叉 · 只在本机".to_owned(), c::WARN);
    }
    if state.replica_absent {
        return ("当前没有副本".to_owned(), c::WARN);
    }
    // 热备 = 池里除当前 driver 以外的节点
    let driver = driver_name(state);
    let me = state.cloud.snapshot.node.as_str();
    let others: Vec<String> = state
        .cloud
        .snapshot
        .nodes
        .iter()
        .filter(|n| n.as_str() != driver)
        .map(|n| if n == me { format!("{n}（本机）") } else { n.clone() })
        .collect();
    if others.is_empty() {
        ("没有热备".to_owned(), c::WARN)
    } else {
        (format!("热备 {}", others.join("、")), c::OK)
    }
}

fn session_button<'a>(state: &'a State, session: &'a SessionSummary) -> Element<'a, Message> {
    let selected = state.selected.as_deref() == Some(session.session_id.as_str());
    let pending = state.pending_for(&session.session_id).next();
    let running = state.is_running(&session.session_id);
    let stopping = state.is_stopping(&session.session_id);
    let fork = is_fork(session);
    // 状态点（文档 09）：实心绿 = 在跑；实心琥珀 = 需要你；空心灰 = 空闲
    let (dot_color, filled) = if pending.is_some() || fork {
        (c::WARN, true)
    } else if running || stopping {
        (c::OK, true)
    } else {
        (c::TEXT_3, false)
    };
    // 第二行只在有话要说时出现；空闲会话只占一行
    let status: Option<String> = if stopping {
        Some("正在停止…".into())
    } else if let Some(p) = pending {
        Some(match p.kind {
            PendingKind::Permission => format!("等你批准 · {}", truncate(&p.message, 14)),
            _ => format!("需要你看一下 · {}", truncate(&p.message, 12)),
        })
    } else if fork {
        Some("分叉 · 丢弃还是继续由你决定".into())
    } else if running {
        Some(match session.driver.as_deref().filter(|d| *d != "local") {
            Some(d) if multi(state) => format!("{d} 在跑"),
            _ => "在跑".into(),
        })
    } else {
        None
    };
    let mut label = column![text(truncate(&session.title, 22))
        .size(fs::SMALL)
        .color(if selected { c::TEXT_1 } else { c::TEXT_2 })]
    .width(Length::Fill);
    if let Some(s) = status {
        label = label.push(text(s).size(fs::META).color(if pending.is_some() || fork {
            c::WARN
        } else {
            c::TEXT_3
        }));
    }
    let indent = if session.parent.is_some() { sp::S5 } else { sp::S2 };
    button(
        row![dot(dot_color, filled), label]
            .spacing(sp::S2)
            .align_y(Alignment::Center),
    )
    .on_press(Message::SelectSession(session.session_id.clone()))
    .style(theme::row_button(selected))
    .padding(iced::Padding {
        top: sp::S1 + 2.0,
        right: sp::S2,
        bottom: sp::S1 + 2.0,
        left: indent,
    })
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

fn main_area(state: &State) -> Element<'_, Message> {
    let mut page = column![].width(Length::Fill).height(Length::Fill);
    if state.selected.is_some() {
        page = page.push(session_header(state));
        page = page.push(hrule());
    }

    let mut content = column![].spacing(sp::S2).width(Length::Fill);
    if state.new_session_open {
        // 表单出现时不再显示空状态，避免两个首屏动作互相重复。
        content = content.push(new_session_inline(state));
    }
    if state.selected.is_none() && !state.new_session_open {
        content = content.push(empty_state(state));
    }
    if selected_is_fork(state) {
        content = content.push(fork_card(state));
    }
    for row in &state.timeline {
        if let Some(el) = timeline_row(row) {
            content = content.push(el);
        }
    }
    if let Some(notice) = &state.notice {
        content = content.push(text(notice).size(fs::META).color(c::TEXT_3));
    }

    page.push(
        scrollable(container(in_column(content)).padding([sp::S5, sp::S6]))
            .anchor_bottom()
            .height(Length::Fill),
    )
    .into()
}

fn hrule() -> Element<'static, Message> {
    container(Space::new().height(1))
        .width(Length::Fill)
        .height(1)
        .style(|_| theme::rule())
        .into()
}

fn session_header(state: &State) -> Element<'_, Message> {
    let session = state.selected.as_deref().and_then(|id| state.session(id));
    let title = session
        .map(|s| s.title.clone())
        .or_else(|| state.selected.clone())
        .unwrap_or_default();
    let running = state.running();
    let stopping = state.stopping();

    // driver 芯片：谁在跑（或上一回合在哪跑）+ epoch
    let driver = driver_name(state);
    // epoch 0 是从没换过手，不值得占位
    let epoch = match state.selected_epoch() {
        0 => String::new(),
        e => format!(" · epoch {e}"),
    };
    let driver_chip = if running {
        format!("● {driver} 在跑{epoch}")
    } else {
        format!("{driver}{epoch}")
    };
    let (replica, replica_color) = replica_chip(state);

    let mut top = row![text(truncate(&title, 40)).size(fs::TITLE).color(c::TEXT_1)]
        .spacing(sp::S2)
        .align_y(Alignment::Center);
    // 分叉会话没有租约，driver/epoch 对它没有意义，只留「分叉 · 只在本机」
    // 单机且没在跑时「本机」是废话，只留「单机」
    if !selected_is_fork(state) && (multi(state) || running) {
        top = top.push(chip(driver_chip, if running { c::OK } else { c::TEXT_2 }));
    }
    top = top.push(chip(replica, replica_color));
    if let Some(reason) = &state.degraded {
        top = top.push(chip(format!("模型降级 · {reason}"), c::WARN));
    }
    if let Some(reason) = &state.external_paused {
        top = top.push(chip(reason.clone(), c::WARN));
    }
    top = top.push(Space::new().width(Length::Fill));
    // 指标（速度原则）：安静的一行小字，没跑过就不显示
    let m = &state.metrics;
    if m.task_duration_ms > 0 || m.tool_calls > 0 {
        top = top.push(
            text(format!(
                "{} · 往返 {} · 工具 {}",
                format_duration(m.task_duration_ms),
                m.model_round_trips,
                m.tool_calls
            ))
            .size(fs::META)
            .color(c::TEXT_3),
        );
    }
    // 停止只在这里一个入口，且只在回合进行中出现
    if running || stopping {
        top = top.push(
            button(
                text(if stopping {
                    "正在停止…".to_owned()
                } else {
                    format!("停止 {}", state.keys.label("session.stop"))
                })
                .size(fs::SMALL),
            )
            .on_press_maybe((!stopping).then_some(Message::StopTurn))
            .style(if stopping { disabled_button } else { outline_button })
            .padding([sp::S1, sp::S3]),
        );
    }

    container(in_column(top))
        .width(Length::Fill)
        .padding([sp::S3, sp::S6])
        .into()
}

fn chip(label: String, color: iced::Color) -> Element<'static, Message> {
    container(text(label).size(fs::META).color(color))
        .padding([2.0, sp::S2])
        .style(move |_| theme::pill(color))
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
        "还没有会话。新建一个，告诉 agent 要做什么。"
    } else {
        "从左边选一个会话，或者新建一个。"
    };
    let footnote = if multi(state) {
        "多机 · 一台掉线时另一台接着跑 · 会话内容只在你的设备之间同步"
    } else {
        "单机 · 断网也能用 · 会话内容只在本机"
    };
    column![
        Space::new().height(sp::S6),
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
        ]
        .spacing(sp::S2),
        Space::new().height(sp::S5),
        text(footnote).size(fs::META).color(c::TEXT_3),
    ]
    .spacing(sp::S2)
    .max_width(560.0)
    .into()
}

/// 分叉会话顶部的说明卡（文档 09「会话已分叉」）：从哪分出来、只在哪、怎么处理。
fn fork_card(state: &State) -> Element<'_, Message> {
    let id = state.selected.as_deref().unwrap_or_default();
    let (base, seq) = jita_protocol::ops::fork_origin(id).unwrap_or((id, 0));
    let base_title = state.session_title(base);
    container(
        column![
            text("分叉会话").size(fs::META).color(c::WARN),
            text(format!(
                "{} 掉线期间在这台机器上多做的提交，没来得及推给其他节点。原会话「{base_title}」已经从 seq {seq} 起由别的节点接着跑，这里是另存的一份。",
                me(state)
            ))
            .size(fs::SMALL)
            .color(c::TEXT_1),
            row![
                button(text("丢弃分叉").size(fs::SMALL))
                    .on_press(Message::DiscardFork)
                    .style(outline_button)
                    .padding([sp::S1, sp::S3]),
                text("想保留就直接在下面发消息继续。丢弃会把日志移到 discarded/，还能找回。")
                    .size(fs::META)
                    .color(c::TEXT_3),
            ]
            .spacing(sp::S3)
            .align_y(Alignment::Center),
        ]
        .spacing(sp::S2),
    )
    .width(Length::Fill)
    .padding([sp::S3, sp::S4])
    .style(approval_style)
    .into()
}

/// 时间线里换 epoch 的一行（文档 09「替补 / 交接事件」）：谁失联、谁接手、从哪继续。
fn epoch_label(
    seq: u64,
    epoch: u64,
    driver: &Option<String>,
    takeover_from: &Option<String>,
    claimed_from: &Option<String>,
) -> String {
    match (driver, takeover_from, claimed_from) {
        (Some(d), Some(from), _) => {
            format!("{from} 失联，{d} 接管 · epoch {epoch} · 从 seq {seq} 继续")
        }
        (Some(d), None, Some(from)) => {
            format!("换到 {d} 继续（上一回合在 {from}）· epoch {epoch} · 从 seq {seq} 继续")
        }
        (Some(d), None, None) => format!("{d} 开始驱动 · epoch {epoch} · 从 seq {seq} 继续"),
        _ => format!("epoch {epoch} · 从 seq {seq} 继续"),
    }
}

/// 时间线一行。检查点是内部记账，只在细节抽屉里汇总，不占时间线。
fn timeline_row(item: &TimelineRow) -> Option<Element<'_, Message>> {
    Some(match item {
        TimelineRow::User(t) => container(
            container(text(t).size(fs::BODY).color(c::TEXT_1))
                .max_width(560.0)
                .padding([sp::S2, sp::S3])
                .style(bubble_style),
        )
        .width(Length::Fill)
        .align_x(alignment::Horizontal::Right)
        .padding([sp::S2, 0.0])
        .into(),
        TimelineRow::Agent(t) => container(text(t).size(fs::BODY).color(c::TEXT_1))
            .padding([sp::S1, 0.0])
            .into(),
        TimelineRow::Tool {
            name,
            args,
            result,
            external,
            error_kind,
            ..
        } => {
            // 一行：状态 · 工具名 · 参数 ……… 右侧结果摘要（文档 09「内部工具调用」）
            let (mark, mark_color) = if error_kind.is_some() {
                ("!", c::WARN)
            } else if result == "…" {
                ("·", c::TEXT_3)
            } else {
                ("✓", c::OK)
            };
            let mut line = row![
                text(mark).size(fs::SMALL).color(mark_color).width(14),
                text(name.clone())
                    .size(fs::SMALL)
                    .font(iced::Font::MONOSPACE)
                    .color(c::TEXT_1),
                text(truncate(args, 60))
                    .size(fs::SMALL)
                    .font(iced::Font::MONOSPACE)
                    .color(c::TEXT_2),
                Space::new().width(Length::Fill),
            ]
            .spacing(sp::S2)
            .align_y(Alignment::Center);
            if *external {
                line = line.push(chip("外部".into(), c::WARN));
            }
            line = line.push(
                text(truncate(result, 48))
                    .size(fs::META)
                    .color(if error_kind.is_some() { c::WARN } else { c::TEXT_3 }),
            );
            container(line).padding([3.0, sp::S2]).into()
        }
        TimelineRow::Checkpoint { .. } => return None,
        TimelineRow::Epoch {
            seq,
            epoch,
            driver,
            takeover_from,
            claimed_from,
            forked,
            fork_discarded,
        } => {
            let line = separator(epoch_label(*seq, *epoch, driver, takeover_from, claimed_from));
            let Some(f) = forked else {
                return Some(line);
            };
            // 接手节点上没推出去的旧提交另存成了分叉会话（只在那台机器上）
            let (note, color) = if *fork_discarded {
                (format!("当时另存的分叉会话 {f} 已丢弃"), c::TEXT_3)
            } else {
                (
                    format!(
                        "{} 上没推出去的提交另存为分叉会话 {f}，在 {} 的侧栏里处理",
                        driver.as_deref().unwrap_or("接手节点"),
                        driver.as_deref().unwrap_or("该节点"),
                    ),
                    c::WARN,
                )
            };
            column![
                line,
                container(text(note).size(fs::META).color(color))
                    .width(Length::Fill)
                    .center_x(Length::Fill),
            ]
            .spacing(sp::S1)
            .into()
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
                    chip(if pending { "外部 · 待批准".into() } else { format!("外部 · {status}") }, c::WARN),
                    text(if message.trim().is_empty() {
                        format!("{action} · {resource}")
                    } else {
                        message.clone()
                    })
                    .size(fs::SMALL)
                    .color(c::TEXT_1),
                    Space::new().width(Length::Fill),
                    text(format!("意图 seq {seq}")).size(fs::META).color(c::TEXT_3),
                ]
                .spacing(sp::S2)
                .align_y(Alignment::Center),
                container(
                    text(format!("{action} {resource}"))
                        .size(fs::SMALL)
                        .font(iced::Font::MONOSPACE)
                        .color(c::TEXT_1),
                )
                .width(Length::Fill)
                .padding([sp::S2, sp::S3])
                .style(|_| theme::code_block()),
            ]
            .spacing(sp::S2);
            if pending {
                let key = intent_key.clone().unwrap_or_default();
                let decide = |approve: bool| Message::DecidePermission {
                    session_id: session_id.clone(),
                    intent_key: key.clone(),
                    action: action.clone(),
                    resources: vec![resource.clone()],
                    approve,
                };
                card = card.push(
                    row![
                        button(text("批准 A").size(fs::SMALL))
                            .on_press(decide(true))
                            .style(primary_button)
                            .padding([sp::S1, sp::S3]),
                        button(text("拒绝 R").size(fs::SMALL))
                            .on_press(decide(false))
                            .style(outline_button)
                            .padding([sp::S1, sp::S3]),
                        button(text("总是允许").size(fs::SMALL))
                            .on_press(Message::PermissionAlways {
                                action: action.clone(),
                                resource: resource.clone(),
                            })
                            .style(ghost_button)
                            .padding([sp::S1, sp::S3]),
                    ]
                    .spacing(sp::S2),
                );
            }
            container(card)
                .width(Length::Fill)
                .padding([sp::S3, sp::S4])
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
                row![
                    chip("需要你处理".into(), c::WARN),
                    text(message).size(fs::SMALL).color(c::TEXT_1),
                    Space::new().width(Length::Fill),
                    text(format!("seq {seq}")).size(fs::META).color(c::TEXT_3),
                ]
                .spacing(sp::S2)
                .align_y(Alignment::Center),
                text(format!("{action} · {resource}"))
                    .size(fs::META)
                    .font(iced::Font::MONOSPACE)
                    .color(c::TEXT_2),
                text("无人值守时这一项已暂停，确认后再继续")
                    .size(fs::META)
                    .color(c::TEXT_3),
            ]
            .spacing(sp::S1),
        )
        .width(Length::Fill)
        .padding([sp::S3, sp::S4])
        .style(approval_style)
        .into(),
        TimelineRow::Stopped(label) => separator(label.clone()),
        TimelineRow::Todo(items) => {
            let mut col = column![text("待办").size(fs::META).color(c::TEXT_3)].spacing(sp::S1);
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
    })
}

fn bubble_style(_theme: &iced::Theme) -> container::Style {
    theme::bubble()
}
fn approval_style(_theme: &iced::Theme) -> container::Style {
    theme::approval_card()
}

/// 居中胶囊 + 两侧细线（文档 09「替补是事件，不是错误」）。
fn separator(label: String) -> Element<'static, Message> {
    let line = || {
        container(Space::new().height(1))
            .width(Length::Fill)
            .height(1)
            .style(|_| theme::rule())
    };
    container(
        row![
            line(),
            container(
                row![
                    text("●").size(8).color(c::ACCENT),
                    text(label).size(fs::META).color(c::TEXT_2),
                ]
                .spacing(sp::S2)
                .align_y(Alignment::Center),
            )
            .padding([sp::S1, sp::S3])
            .style(card_style),
            line(),
        ]
        .spacing(sp::S2)
        .align_y(Alignment::Center),
    )
    .padding([sp::S2, 0.0])
    .into()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// 细节抽屉：节点与租约、检查点、指标。内容全部来自日志投影。
fn drawer(state: &State) -> Element<'_, Message> {
    if !state.inspector_open {
        return Space::new().width(0).into();
    }
    let checkpoints: Vec<(u64, &str)> = state
        .timeline
        .iter()
        .filter_map(|r| match r {
            TimelineRow::Checkpoint { seq, workspace } => Some((*seq, workspace.as_str())),
            _ => None,
        })
        .collect();
    let kv = |k: &str, v: String| -> Element<'static, Message> {
        row![
            text(k.to_owned()).size(fs::SMALL).color(c::TEXT_3),
            Space::new().width(Length::Fill),
            text(v).size(fs::SMALL).color(c::TEXT_1),
        ]
        .into()
    };
    let (replica, _) = replica_chip(state);
    let m = &state.metrics;
    let mut col = column![
        row![
            text("细节").size(fs::TITLE).color(c::TEXT_1),
            Space::new().width(Length::Fill),
            text(format!("{} 收起", state.keys.label("inspector.toggle")))
                .size(fs::META)
                .color(c::TEXT_3),
        ]
        .align_y(Alignment::Center),
        text("节点").size(fs::META).color(c::TEXT_3),
        kv("本机", me(state).to_owned()),
    ]
    .spacing(sp::S2);
    if state.selected.is_some() {
        col = col
            .push(kv("driver", driver_name(state)))
            .push(kv("epoch", state.selected_epoch().to_string()))
            .push(kv("副本", replica))
            .push(Space::new().height(sp::S2))
            .push(text("检查点").size(fs::META).color(c::TEXT_3))
            .push(kv("数量", checkpoints.len().to_string()));
        if let Some((seq, ws)) = checkpoints.last() {
            col = col
                .push(kv("最近 seq", seq.to_string()))
                .push(kv("工作区", ws.chars().take(10).collect()));
        }
        col = col
            .push(Space::new().height(sp::S2))
            .push(text("本回合").size(fs::META).color(c::TEXT_3))
            .push(kv("总耗时", format_duration(m.task_duration_ms)))
            .push(kv("模型往返", m.model_round_trips.to_string()))
            .push(kv("工具调用", m.tool_calls.to_string()));
    }
    container(col)
        .width(280)
        .height(Length::Fill)
        .padding(sp::S4)
        .style(sidebar_style)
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
    container(in_column(r))
        .width(Length::Fill)
        .padding([sp::S1, sp::S6])
        .into()
}

/// 输入框 + 下方一行：agent、模型来源、发送。停止在会话顶栏。
fn composer(state: &State) -> Element<'_, Message> {
    if state.selected.is_none() {
        // 没有会话时不能发送；首屏由空状态给出任务入口。
        return Space::new().height(0).into();
    }
    let placeholder = if state.slash_hint {
        "/new · /stop · /settings"
    } else {
        "纠正、补充，或者让它做下一件事…"
    };
    let agent_name = state
        .agent()
        .map(|a| a.name.as_str())
        .unwrap_or(&state.agent_id);
    let mut meta = row![
        button(text(format!("agent · {agent_name}")).size(fs::META))
            .on_press(Message::OpenAgentSelect)
            .style(ghost_button)
            .padding([2.0, sp::S2]),
    ]
    .spacing(sp::S1)
    .align_y(Alignment::Center);
    if state.configured() {
        meta = meta.push(
            text(format!("模型 · {}", state.settings.settings.model))
                .size(fs::META)
                .color(c::TEXT_3),
        );
    } else {
        meta = meta.push(
            button(text("脚本模式 · 未配置模型 · 去配置").size(fs::META))
                .on_press(Message::OpenSettings)
                .style(ghost_button)
                .padding([2.0, sp::S2]),
        );
    }
    meta = meta.push(Space::new().width(Length::Fill));
    meta = meta.push(
        button(text("发送 ⏎").size(fs::SMALL))
            .on_press(Message::Submit)
            .style(primary_button)
            .padding([sp::S1, sp::S3]),
    );
    container(in_column(
        column![
            text_input(placeholder, state.draft.as_str())
                .id("composer")
                .on_input(Message::Draft)
                .on_submit(Message::Submit)
                .size(fs::BODY)
                .padding([sp::S2 + 2.0, sp::S3])
                .style(composer_input),
            meta,
        ]
        .spacing(sp::S2),
    ))
    .width(Length::Fill)
    .padding(iced::Padding {
        top: sp::S2,
        right: sp::S6,
        bottom: sp::S4,
        left: sp::S6,
    })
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
                .style(sidebar_style),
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
