//! 视觉语言：把 `docs/ui/mockups/tokens.css` 的数值翻译成 iced 主题与样式函数。
//! 组件只从这里取值，不散落魔法数。

use iced::widget::{button, container, text_input};
use iced::{Color, Theme, theme::Palette};

pub mod fs {
    pub const META: f32 = 12.0;
    pub const SMALL: f32 = 13.0;
    pub const BODY: f32 = 14.5;
    pub const TITLE: f32 = 17.0;
    pub const DISPLAY: f32 = 24.0;
}

pub mod sp {
    pub const S1: f32 = 4.0;
    pub const S2: f32 = 8.0;
    pub const S3: f32 = 12.0;
    pub const S4: f32 = 16.0;
    pub const S5: f32 = 24.0;
    pub const S6: f32 = 32.0;
}

pub mod r {
    pub const CONTROL: f32 = 6.0;
    pub const CARD: f32 = 8.0;
    pub const BUBBLE: f32 = 12.0;
}

pub mod c {
    use iced::Color;
    pub const BG_WINDOW: Color = Color::from_rgb(0.067, 0.071, 0.078); // #111214
    pub const BG_PANEL: Color = Color::from_rgb(0.086, 0.090, 0.102); // #16171a
    pub const BG_RAISED: Color = Color::from_rgb(0.114, 0.122, 0.137); // #1d1f23
    pub const BG_HOVER: Color = Color::from_rgb(0.141, 0.149, 0.169); // #24262b
    pub const BORDER: Color = Color::from_rgb(0.165, 0.173, 0.192); // #2a2c31
    pub const TEXT_1: Color = Color::from_rgb(0.910, 0.910, 0.894); // #e8e8e4
    pub const TEXT_2: Color = Color::from_rgb(0.639, 0.643, 0.620); // #a3a49e
    pub const TEXT_3: Color = Color::from_rgb(0.431, 0.435, 0.416); // #6e6f6a
    pub const ACCENT: Color = Color::from_rgb(0.561, 0.639, 1.0); // #8fa3ff
    pub const ACCENT_TEXT: Color = Color::from_rgb(0.059, 0.071, 0.125);
    pub const OK: Color = Color::from_rgb(0.298, 0.765, 0.541); // #4cc38a
    pub const WARN: Color = Color::from_rgb(0.898, 0.651, 0.180); // #e5a54b
    pub const DANGER: Color = Color::from_rgb(0.937, 0.420, 0.373); // #ef6b5f
    pub const CODE_BG: Color = Color::from_rgb(0.051, 0.055, 0.063);
}

pub fn theme() -> Theme {
    Theme::custom(
        "Jita",
        Palette {
            background: c::BG_WINDOW,
            text: c::TEXT_1,
            primary: c::ACCENT,
            success: c::OK,
            warning: c::WARN,
            danger: c::DANGER,
        },
    )
}

fn border(color: Color) -> iced::Border {
    iced::Border {
        color,
        width: 1.0,
        radius: r::CONTROL.into(),
    }
}

pub fn window() -> container::Style {
    container::Style {
        background: Some(c::BG_WINDOW.into()),
        text_color: Some(c::TEXT_1),
        ..Default::default()
    }
}

pub fn band() -> container::Style {
    container::Style {
        background: Some(c::BG_PANEL.into()),
        border: iced::Border {
            color: c::BORDER,
            width: 0.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn rail() -> container::Style {
    container::Style {
        background: Some(c::BG_WINDOW.into()),
        border: iced::Border {
            color: c::BORDER,
            width: 0.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn card() -> container::Style {
    container::Style {
        background: Some(c::BG_RAISED.into()),
        border: border(c::BORDER),
        ..Default::default()
    }
}

pub fn bubble() -> container::Style {
    container::Style {
        background: Some(c::BG_RAISED.into()),
        border: border(c::BORDER),
        ..Default::default()
    }
}

pub fn approval_card() -> container::Style {
    container::Style {
        background: Some(c::BG_RAISED.into()),
        border: border(c::WARN),
        ..Default::default()
    }
}

pub fn code_block() -> container::Style {
    container::Style {
        background: Some(c::CODE_BG.into()),
        border: border(c::BORDER),
        ..Default::default()
    }
}

pub fn scrim() -> container::Style {
    container::Style {
        background: Some(Color::from_rgba(0.0, 0.0, 0.0, 0.55).into()),
        ..Default::default()
    }
}

pub fn primary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => c::ACCENT.scale_alpha(0.88),
        _ => c::ACCENT,
    };
    button::Style {
        background: Some(bg.into()),
        text_color: c::ACCENT_TEXT,
        border: iced::Border {
            color: c::ACCENT,
            width: 1.0,
            radius: r::CONTROL.into(),
        },
        ..Default::default()
    }
}

pub fn ghost_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => Some(c::BG_HOVER.into()),
        _ => None,
    };
    button::Style {
        background: bg,
        text_color: c::TEXT_2,
        border: iced::Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: r::CONTROL.into(),
        },
        ..Default::default()
    }
}

pub fn outline_button(_theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => Some(c::BG_HOVER.into()),
        _ => Some(c::BG_RAISED.into()),
    };
    button::Style {
        background: bg,
        text_color: c::TEXT_1,
        border: border(c::BORDER),
        ..Default::default()
    }
}

pub fn danger_button(_theme: &Theme, _status: button::Status) -> button::Style {
    button::Style {
        background: None,
        text_color: c::DANGER,
        border: iced::Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: r::CONTROL.into(),
        },
        ..Default::default()
    }
}

/// 禁用按钮只降低文字对比度，不改布局；避免按钮消失导致工具栏跳动。
pub fn disabled_button(_theme: &Theme, _status: button::Status) -> button::Style {
    button::Style {
        background: None,
        text_color: c::TEXT_3,
        border: iced::Border {
            color: c::BORDER,
            width: 1.0,
            radius: r::CONTROL.into(),
        },
        ..Default::default()
    }
}

pub fn composer_input(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    let border_color = match status {
        text_input::Status::Focused { .. } => c::ACCENT,
        _ => c::BORDER,
    };
    text_input::Style {
        background: c::BG_RAISED.into(),
        border: iced::Border {
            color: border_color,
            width: 1.0,
            radius: r::CONTROL.into(),
        },
        icon: c::TEXT_3,
        placeholder: c::TEXT_3,
        value: c::TEXT_1,
        selection: c::ACCENT.scale_alpha(0.25),
    }
}

pub fn field_input(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    composer_input(_theme, status)
}

/// 侧栏：比主区浮一层（窗口 → 面板）。
pub fn sidebar() -> container::Style {
    container::Style {
        background: Some(c::BG_PANEL.into()),
        text_color: Some(c::TEXT_1),
        ..Default::default()
    }
}

/// 状态芯片：淡色底 + 同色字，只表达状态，不做按钮。
pub fn pill(color: Color) -> container::Style {
    container::Style {
        background: Some(color.scale_alpha(0.12).into()),
        border: iced::Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

/// 1px 细线（分隔与事件两侧）。
pub fn rule() -> container::Style {
    container::Style {
        background: Some(c::BORDER.into()),
        ..Default::default()
    }
}

/// 侧栏里的会话行：选中用底色区分，不加边框。
pub fn row_button(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let bg = match (selected, status) {
            (true, _) => Some(c::BG_HOVER.into()),
            (false, button::Status::Hovered | button::Status::Pressed) => Some(c::BG_RAISED.into()),
            _ => None,
        };
        button::Style {
            background: bg,
            text_color: c::TEXT_1,
            border: iced::Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: r::CONTROL.into(),
            },
            ..Default::default()
        }
    }
}
