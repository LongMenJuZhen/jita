//! 快捷键：一张平铺的动作 → 按键表 + 简单的用户覆盖文件。
//!
//! 不做多键 chord、context 表达式、平台块、优先级与冲突检测：一个按键只对应
//! 一个动作，用户文件每行一条 `动作=按键`（`#` 开头为注释）。
//! 文件：`~/.config/jita/keymap.conf`（`JITA_KEYMAP` 可直接指定）。

use iced::keyboard::key::Named;
use iced::keyboard::{Key, Modifiers};
use std::path::PathBuf;

/// 可绑定动作：`id` 用于 keymap.conf 与代码分派。
#[derive(Clone, Copy, Debug)]
pub struct ActionDef {
    pub id: &'static str,
    pub description: &'static str,
    pub group: &'static str,
}

pub const ACTIONS: &[ActionDef] = &[
    ActionDef {
        id: "settings.open",
        description: "设置（模型提供方 + 多机）",
        group: "页面",
    },
    ActionDef {
        id: "settings.multi_node",
        description: "设置 →「多机 · Cloudflare」",
        group: "页面",
    },
    ActionDef {
        id: "settings.close",
        description: "关闭浮层 / 返回会话 / 清空输入",
        group: "页面",
    },
    ActionDef {
        id: "agent.select",
        description: "选择 agent",
        group: "页面",
    },
    ActionDef {
        id: "session.new",
        description: "新建会话",
        group: "会话",
    },
    ActionDef {
        id: "session.stop",
        description: "停止当前回合",
        group: "会话",
    },
    ActionDef {
        id: "session.approve",
        description: "批准外部操作",
        group: "会话",
    },
    ActionDef {
        id: "session.reject",
        description: "拒绝外部操作",
        group: "会话",
    },
    ActionDef {
        id: "session.select_digit",
        description: "切换第 1–9 个会话",
        group: "会话",
    },
    ActionDef {
        id: "inspector.toggle",
        description: "收起 / 展开细节抽屉",
        group: "布局",
    },
    ActionDef {
        id: "completion.tab",
        description: "补全 @ 提及 / 切换 agent",
        group: "输入",
    },
];

pub fn action(id: &str) -> Option<&'static ActionDef> {
    ACTIONS.iter().find(|a| a.id == id)
}

/// 内置默认绑定。`secondary` = 平台主修饰键（macOS ⌘、Linux Ctrl）。
pub const DEFAULT_BINDINGS: &[(&str, &str)] = &[
    ("settings.open", "secondary-shift-k"),
    ("settings.multi_node", "secondary-shift-m"),
    ("settings.close", "esc"),
    ("agent.select", "secondary-shift-a"),
    ("session.new", "secondary-n"),
    ("session.stop", "secondary-."),
    // 裸字符键会与输入冲突（jita 暂不感知输入框焦点），默认一律带修饰键；
    // 不用 Ctrl+Enter（composer 的 Enter 会发送），改用 Ctrl+Alt+A/R。
    ("session.approve", "secondary-alt-a"),
    ("session.reject", "secondary-alt-r"),
    ("session.select_digit", "alt-1"),
    ("session.select_digit", "alt-2"),
    ("session.select_digit", "alt-3"),
    ("session.select_digit", "alt-4"),
    ("session.select_digit", "alt-5"),
    ("session.select_digit", "alt-6"),
    ("session.select_digit", "alt-7"),
    ("session.select_digit", "alt-8"),
    ("session.select_digit", "alt-9"),
    ("inspector.toggle", "secondary-\\"),
    ("completion.tab", "tab"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub key: String,
    pub ctrl: bool,
    /// 平台主修饰键（macOS ⌘；Linux 上并入 ctrl）
    pub secondary: bool,
    pub shift: bool,
    pub alt: bool,
}

fn normalize_key(s: &str) -> Option<String> {
    Some(
        match s {
            "esc" | "escape" => "esc".into(),
            "tab" => "tab".into(),
            "enter" | "return" => "enter".into(),
            "space" => "space".into(),
            "up" => "up".into(),
            "down" => "down".into(),
            "left" => "left".into(),
            "right" => "right".into(),
            "pageup" => "pageup".into(),
            "pagedown" => "pagedown".into(),
            "home" => "home".into(),
            "end" => "end".into(),
            "delete" | "del" => "delete".into(),
            "backspace" => "backspace".into(),
            other if other.chars().count() == 1 => other.to_lowercase(),
            _ => return None,
        }
        .to_string(),
    )
}

impl Shortcut {
    /// 解析单个组合键：`ctrl-shift-k` / `secondary-enter` / `tab` / `ctrl++`。
    /// 同时兼容 `+` 分隔写法。
    pub fn parse(spec: &str) -> Option<Self> {
        let mut rest = spec.trim().to_lowercase();
        if rest.is_empty() {
            return None;
        }
        let mut ctrl = false;
        let mut secondary = false;
        let mut shift = false;
        let mut alt = false;
        loop {
            let mut hit = false;
            for (prefix, kind) in [
                ("secondary-", 0u8),
                ("secondary+", 0),
                ("cmd-", 0),
                ("cmd+", 0),
                ("win-", 0),
                ("win+", 0),
                ("super-", 0),
                ("super+", 0),
                ("ctrl-", 1),
                ("ctrl+", 1),
                ("alt-", 2),
                ("alt+", 2),
                ("option-", 2),
                ("option+", 2),
                ("shift-", 3),
                ("shift+", 3),
            ] {
                if let Some(stripped) = rest.strip_prefix(prefix) {
                    match kind {
                        0 => secondary = true,
                        1 => ctrl = true,
                        2 => alt = true,
                        3 => shift = true,
                        _ => {}
                    }
                    rest = stripped.to_string();
                    hit = true;
                    break;
                }
            }
            if !hit {
                break;
            }
        }
        let key = normalize_key(&rest)?;
        // 非 macOS 上 secondary 就是 Ctrl，统一成一个位，避免「同一个键匹配不上」。
        let (ctrl, secondary) = if cfg!(target_os = "macos") {
            (ctrl, secondary)
        } else if secondary {
            (true, false)
        } else {
            (ctrl, false)
        };
        Some(Self {
            key,
            ctrl,
            secondary,
            shift,
            alt,
        })
    }

    /// 把 iced 的实际按键转换成规范按键；纯修饰键 / 不支持的键返回 None。
    pub fn from_iced(key: &Key, modifiers: Modifiers) -> Option<Self> {
        let key = match key {
            Key::Character(c) => c.to_lowercase(),
            Key::Named(Named::Escape) => "esc".into(),
            Key::Named(Named::Tab) => "tab".into(),
            Key::Named(Named::Enter) => "enter".into(),
            Key::Named(Named::Space) => "space".into(),
            Key::Named(Named::ArrowUp) => "up".into(),
            Key::Named(Named::ArrowDown) => "down".into(),
            Key::Named(Named::ArrowLeft) => "left".into(),
            Key::Named(Named::ArrowRight) => "right".into(),
            Key::Named(Named::PageUp) => "pageup".into(),
            Key::Named(Named::PageDown) => "pagedown".into(),
            Key::Named(Named::Home) => "home".into(),
            Key::Named(Named::End) => "end".into(),
            Key::Named(Named::Delete) => "delete".into(),
            Key::Named(Named::Backspace) => "backspace".into(),
            _ => return None,
        };
        let mac = cfg!(target_os = "macos");
        let ctrl = modifiers.contains(Modifiers::CTRL);
        let secondary = modifiers.contains(Modifiers::COMMAND);
        let (ctrl, secondary) = if mac {
            (ctrl, secondary)
        } else {
            (ctrl || secondary, false)
        };
        Some(Self {
            key,
            ctrl,
            secondary,
            shift: modifiers.contains(Modifiers::SHIFT),
            alt: modifiers.contains(Modifiers::ALT),
        })
    }

    /// 平台标签：Linux `Ctrl+Shift+K`，macOS `⌘⇧K`。
    pub fn label(&self) -> String {
        let mac = cfg!(target_os = "macos");
        let mut parts = Vec::new();
        if self.secondary {
            parts.push(if mac { "⌘".to_string() } else { "Ctrl".to_string() });
        }
        if self.ctrl {
            parts.push(if mac { "⌃".to_string() } else { "Ctrl".to_string() });
        }
        if self.alt {
            parts.push(if mac { "⌥".to_string() } else { "Alt".to_string() });
        }
        if self.shift {
            parts.push(if mac { "⇧".to_string() } else { "Shift".to_string() });
        }
        let key = match self.key.as_str() {
            "esc" => "Esc".into(),
            "tab" => "Tab".into(),
            "enter" => "Enter".into(),
            "space" => "Space".into(),
            "up" => "Up".into(),
            "down" => "Down".into(),
            "left" => "Left".into(),
            "right" => "Right".into(),
            "pageup" => "PageUp".into(),
            "pagedown" => "PageDown".into(),
            "home" => "Home".into(),
            "end" => "End".into(),
            "delete" => "Delete".into(),
            "backspace" => "Backspace".into(),
            other => other.to_uppercase(),
        };
        parts.push(key);
        parts.join(if mac { "" } else { "+" })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Builtin,
    User,
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub action: String,
    pub shortcut: Shortcut,
    pub source: Source,
}

#[derive(Default)]
pub struct KeyMap {
    pub bindings: Vec<Binding>,
    pub error: Option<String>,
    pub unknown_actions: Vec<String>,
}

impl KeyMap {
    /// `JITA_KEYMAP` > 与 provider.toml 同目录的 `keymap.conf`。
    pub fn path() -> PathBuf {
        if let Some(p) = std::env::var_os("JITA_KEYMAP") {
            return PathBuf::from(p);
        }
        jita_protocol::provider_config_path()
            .parent()
            .map(|p| p.join("keymap.conf"))
            .unwrap_or_else(|| PathBuf::from("keymap.conf"))
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    fn builtin_bindings() -> Vec<Binding> {
        DEFAULT_BINDINGS
            .iter()
            .filter_map(|(action, spec)| {
                Shortcut::parse(spec).map(|shortcut| Binding {
                    action: (*action).to_owned(),
                    shortcut,
                    source: Source::Builtin,
                })
            })
            .collect()
    }

    pub fn load_from(path: &std::path::Path) -> Self {
        let mut map = KeyMap {
            bindings: Self::builtin_bindings(),
            ..Default::default()
        };
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => return map,
        };
        for (line_no, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((action_id, spec)) = line.split_once('=') else {
                map.error
                    .get_or_insert_with(|| format!("第 {} 行缺少 `=`：{line}", line_no + 1));
                continue;
            };
            let action_id = action_id.trim();
            let spec = spec.trim();
            if action(action_id).is_none() {
                map.unknown_actions.push(action_id.to_owned());
                continue;
            }
            let Some(shortcut) = Shortcut::parse(spec) else {
                map.error
                    .get_or_insert_with(|| format!("第 {} 行按键无效：{spec}", line_no + 1));
                continue;
            };
            map.bindings.retain(|b| b.action != action_id);
            map.bindings.push(Binding {
                action: action_id.to_owned(),
                shortcut,
                source: Source::User,
            });
        }
        map.unknown_actions.sort();
        map.unknown_actions.dedup();
        map
    }

    /// 当前按键命中的动作。后加载的用户绑定覆盖默认绑定。
    pub fn resolve(&self, shortcut: &Shortcut) -> Option<&Binding> {
        self.bindings
            .iter()
            .rev()
            .find(|b| &b.shortcut == shortcut)
    }

    pub fn bindings_for<'a>(&'a self, action: &str) -> Vec<&'a Binding> {
        self.bindings
            .iter()
            .filter(|b| b.action == action)
            .collect()
    }

    /// 状态带/文案用：第一个生效按键的标签；没有返回「未绑定」。
    pub fn label(&self, action_id: &str) -> String {
        self.bindings_for(action_id)
            .first()
            .map(|b| b.shortcut.label())
            .unwrap_or_else(|| "未绑定".into())
    }
}

/// 设置页分组：按 ActionDef 的 group 列出全部动作。
pub fn grouped_actions() -> Vec<(&'static str, Vec<&'static ActionDef>)> {
    let mut groups: Vec<&'static str> = Vec::new();
    for a in ACTIONS {
        if !groups.contains(&a.group) {
            groups.push(a.group);
        }
    }
    groups
        .into_iter()
        .map(|g| (g, ACTIONS.iter().filter(|a| a.group == g).collect()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_keymap(name: &str, content: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jita-keymap-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("keymap.conf");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        path
    }

    #[test]
    fn shortcut_parses_single_combinations() {
        let one = Shortcut::parse("secondary-shift-k").unwrap();
        if cfg!(target_os = "macos") {
            assert!(one.secondary);
        } else {
            assert!(one.ctrl, "Linux 上 secondary 并入 Ctrl");
        }
        assert!(one.shift);
        assert_eq!(one.key, "k");
        assert_eq!(
            one.label(),
            if cfg!(target_os = "macos") { "⌘⇧K" } else { "Ctrl+Shift+K" }
        );

        let esc = Shortcut::parse("esc").unwrap();
        assert_eq!(esc.key, "esc");
        assert_eq!(esc.label(), "Esc");

        // 旧写法兼容
        let plus = Shortcut::parse("ctrl+shift+m").unwrap();
        assert_eq!(plus.key, "m");
        assert!(plus.ctrl || plus.secondary);
        assert!(plus.shift);
        // 多键序列不再支持
        assert!(Shortcut::parse("ctrl-k ctrl-m").is_none());
    }

    #[test]
    fn default_bindings_cover_documented_high_frequency_actions() {
        let map = KeyMap::load_from(std::path::Path::new("/nonexistent/keymap.conf"));
        for action_id in [
            "settings.open",
            "settings.multi_node",
            "settings.close",
            "agent.select",
            "session.new",
            "session.stop",
            "session.approve",
            "session.reject",
            "inspector.toggle",
            "completion.tab",
        ] {
            assert!(
                !map.bindings_for(action_id).is_empty(),
                "缺少默认绑定：{action_id}"
            );
        }
        let active = Shortcut::parse("secondary-shift-k").unwrap();
        assert_eq!(map.resolve(&active).unwrap().action, "settings.open");
        let digit = Shortcut::parse("alt-3").unwrap();
        assert_eq!(map.resolve(&digit).unwrap().action, "session.select_digit");
    }

    #[test]
    fn user_file_overrides_action_with_simple_lines() {
        let path = temp_keymap(
            "override",
            "# 动作=按键\nsettings.multi_node = ctrl-alt-m\n",
        );
        let map = KeyMap::load_from(&path);
        assert!(map.error.is_none(), "{:?}", map.error);
        let shortcut = Shortcut::parse("ctrl-alt-m").unwrap();
        let binding = map.resolve(&shortcut).expect("应有用户绑定");
        assert_eq!(binding.action, "settings.multi_node");
        assert_eq!(binding.source, Source::User);
        assert_eq!(map.bindings_for("settings.multi_node").len(), 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn bad_lines_and_unknown_actions_are_reported() {
        let path = temp_keymap(
            "bad",
            "nonsense line\nno_such.action = ctrl-x\nsession.new = ctrl-k ctrl-m\n",
        );
        let map = KeyMap::load_from(&path);
        assert!(map.error.is_some(), "坏行应报错");
        assert!(map.unknown_actions.contains(&"no_such.action".to_owned()));
        // 坏配置时默认绑定仍可用
        assert!(map
            .resolve(&Shortcut::parse("secondary-n").unwrap())
            .is_some());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
