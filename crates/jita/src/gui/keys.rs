//! 快捷键管理：单一来源定义（默认绑定 + 说明 + 分组）、平台标签、解析匹配、
//! 用户配置覆盖（`shortcuts.toml`）与冲突检测。
//!
//! 所有绑定与界面文案都从这里读，避免「绑定 Ctrl、文案写 ⌘」再次漂移。
//! 配置文件与 `provider.toml` 同目录；可用 `JITA_SHORTCUTS_CONFIG` 直接指定。

use iced::keyboard::key::Named;
use iced::keyboard::{Key, Modifiers};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 一条快捷键的默认定义。`id` 稳定、用于配置文件与代码匹配；
/// `spec` 是默认绑定（`cmd` 表示平台主修饰键：macOS ⌘ / 其它 Ctrl）。
#[derive(Clone, Copy, Debug)]
pub struct Shortcut {
    pub id: &'static str,
    pub spec: &'static str,
    pub description: &'static str,
    pub group: &'static str,
}

/// 全部可管理快捷键（设置页按 group 列出；绑定与文案都以此为准）。
pub const SHORTCUTS: &[Shortcut] = &[
    Shortcut {
        id: "settings",
        spec: "cmd+shift+k",
        description: "设置（模型提供方 + 多机）",
        group: "页面",
    },
    Shortcut {
        id: "multi_node",
        spec: "cmd+shift+m",
        description: "设置 →「多机 · Cloudflare」",
        group: "页面",
    },
    Shortcut {
        id: "agent_select",
        spec: "cmd+shift+a",
        description: "选择 agent",
        group: "页面",
    },
    Shortcut {
        id: "new_session",
        spec: "cmd+n",
        description: "新建会话",
        group: "会话",
    },
    Shortcut {
        id: "stop",
        spec: "cmd+.",
        description: "停止当前回合",
        group: "会话",
    },
    Shortcut {
        id: "approve",
        spec: "a",
        description: "批准外部操作（composer 为空时）",
        group: "会话",
    },
    Shortcut {
        id: "reject",
        spec: "r",
        description: "拒绝外部操作（composer 为空时）",
        group: "会话",
    },
    Shortcut {
        id: "session_digit",
        spec: "1..9",
        description: "切换第 1–9 个会话",
        group: "会话",
    },
    Shortcut {
        id: "inspector",
        spec: "cmd+\\",
        description: "收起 / 展开细节抽屉",
        group: "布局",
    },
    Shortcut {
        id: "complete",
        spec: "tab",
        description: "补全 @ 提及 / 切换 agent",
        group: "输入",
    },
    Shortcut {
        id: "close",
        spec: "esc",
        description: "关闭浮层 / 返回会话 / 清空输入",
        group: "通用",
    },
];

/// 设置页分组顺序。
pub const GROUPS: &[&str] = &["页面", "会话", "布局", "输入", "通用"];

pub fn default_spec(id: &str) -> Option<&'static str> {
    SHORTCUTS.iter().find(|s| s.id == id).map(|s| s.spec)
}

/// 平台标签：macOS `⌘⇧K`，其它 `Ctrl+Shift+K`。
pub fn label(spec: &str) -> String {
    let mac = cfg!(target_os = "macos");
    if spec == "1..9" {
        return if mac { "1…9".into() } else { "1–9".into() };
    }
    let mut parts = Vec::new();
    for part in spec.split('+') {
        let text = match part {
            "cmd" | "ctrl" => {
                if mac {
                    "⌘"
                } else {
                    "Ctrl"
                }
            }
            "shift" => {
                if mac {
                    "⇧"
                } else {
                    "Shift"
                }
            }
            "alt" => {
                if mac {
                    "⌥"
                } else {
                    "Alt"
                }
            }
            "esc" => "Esc",
            "tab" => "Tab",
            "enter" => "Enter",
            other => {
                parts.push(other.to_uppercase());
                continue;
            }
        };
        parts.push(text.to_string());
    }
    parts.join(if mac { "" } else { "+" })
}

#[derive(Clone, Debug)]
struct Binding {
    key: Key,
    modifiers: Modifiers,
}

fn parse_key(part: &str) -> Option<Key> {
    Some(match part {
        "esc" | "escape" => Key::Named(Named::Escape),
        "tab" => Key::Named(Named::Tab),
        "enter" | "return" => Key::Named(Named::Enter),
        "space" => Key::Named(Named::Space),
        "up" => Key::Named(Named::ArrowUp),
        "down" => Key::Named(Named::ArrowDown),
        "left" => Key::Named(Named::ArrowLeft),
        "right" => Key::Named(Named::ArrowRight),
        "pageup" => Key::Named(Named::PageUp),
        "pagedown" => Key::Named(Named::PageDown),
        other if other.chars().count() == 1 => Key::Character(other.to_owned().into()),
        _ => return None,
    })
}

fn parse(spec: &str) -> Option<Binding> {
    let mut modifiers = Modifiers::empty();
    let mut key = None;
    for part in spec.split('+') {
        match part {
            "cmd" | "ctrl" => modifiers |= Modifiers::COMMAND,
            "shift" => modifiers |= Modifiers::SHIFT,
            "alt" => modifiers |= Modifiers::ALT,
            "" => {}
            other => key = Some(parse_key(other)?),
        }
    }
    Some(Binding {
        key: key?,
        modifiers,
    })
}

fn key_matches(expected: &Key, actual: &Key) -> bool {
    match (expected, actual) {
        (Key::Character(a), Key::Character(b)) => a.eq_ignore_ascii_case(b),
        _ => expected == actual,
    }
}

/// 规范化 spec（用于冲突检测）：解析后按修饰键 + 键名比较。
fn canonical(spec: &str) -> Option<String> {
    let b = parse(spec)?;
    Some(format!("{:?}|{:?}", b.modifiers, b.key))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub spec: &'static str,
    pub first: &'static str,
    pub second: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct KeyMap {
    overrides: BTreeMap<String, String>,
    /// 配置文件解析失败时的可读原因（设置页显示，不静默吞掉）
    pub error: Option<String>,
}

#[derive(Deserialize, Default)]
struct File {
    #[serde(default)]
    shortcuts: BTreeMap<String, String>,
}

impl KeyMap {
    /// 配置文件路径：`JITA_SHORTCUTS_CONFIG` > 与 provider.toml 同目录的 `shortcuts.toml`。
    pub fn path() -> PathBuf {
        if let Some(p) = std::env::var_os("JITA_SHORTCUTS_CONFIG") {
            return PathBuf::from(p);
        }
        jita_protocol::provider_config_path()
            .parent()
            .map(|p| p.join("shortcuts.toml"))
            .unwrap_or_else(|| PathBuf::from("shortcuts.toml"))
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => return Self::default(),
        };
        match toml::from_str::<File>(&text) {
            Ok(file) => Self {
                overrides: file.shortcuts,
                error: None,
            },
            Err(e) => Self {
                overrides: BTreeMap::new(),
                error: Some(format!("{} 解析失败：{e}", path.display())),
            },
        }
    }

    pub fn effective(&self, id: &str) -> String {
        self.overrides
            .get(id)
            .cloned()
            .or_else(|| default_spec(id).map(str::to_owned))
            .unwrap_or_default()
    }

    pub fn label(&self, id: &str) -> String {
        label(&self.effective(id))
    }

    pub fn is_overridden(&self, id: &str) -> bool {
        self.overrides.contains_key(id)
    }

    pub fn overrides(&self) -> &BTreeMap<String, String> {
        &self.overrides
    }

    /// 按 id 匹配一次按键。未定义的 id / 无法解析的 spec 返回 false；
    /// 只比较 COMMAND/SHIFT/ALT 三位，忽略大小写与其它修饰键。
    pub fn matches(&self, id: &str, key: &Key, modifiers: Modifiers) -> bool {
        let Some(binding) = parse(&self.effective(id)) else {
            return false;
        };
        if !key_matches(&binding.key, key) {
            return false;
        }
        let mask = Modifiers::COMMAND | Modifiers::SHIFT | Modifiers::ALT;
        (modifiers & mask) == binding.modifiers
    }

    /// 两个动作绑定到同一按键（只提示，不改变行为；后加载者不会覆盖前者，
    /// 实际匹配按 `handle_event` 的顺序，冲突时会同时命中，设置页红色提示用户改配置）。
    pub fn conflicts(&self) -> Vec<Conflict> {
        let mut seen: BTreeMap<String, (&'static str, &'static str)> = BTreeMap::new();
        let mut out = Vec::new();
        for s in SHORTCUTS {
            if s.spec == "1..9" {
                continue;
            }
            let spec = self.effective(s.id);
            let Some(c) = canonical(&spec) else {
                continue;
            };
            if let Some((first, first_spec)) = seen.get(&c) {
                out.push(Conflict {
                    spec: first_spec,
                    first,
                    second: s.id,
                });
            } else {
                seen.insert(c, (s.id, default_spec(s.id).unwrap_or("")));
            }
        }
        out
    }
}

/// 供设置页显示：所有覆盖项（id, spec）。
pub fn grouped_shortcuts() -> Vec<(&'static str, Vec<&'static Shortcut>)> {
    GROUPS
        .iter()
        .map(|g| {
            (
                *g,
                SHORTCUTS.iter().filter(|s| s.group == *g).collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_is_platform_aware() {
        if cfg!(target_os = "macos") {
            assert_eq!(label("cmd+shift+k"), "⌘⇧K");
            assert_eq!(label("cmd+n"), "⌘N");
            assert_eq!(label("cmd+."), "⌘.");
        } else {
            assert_eq!(label("cmd+shift+k"), "Ctrl+Shift+K");
            assert_eq!(label("cmd+n"), "Ctrl+N");
            assert_eq!(label("cmd+."), "Ctrl+.");
            assert_eq!(label("cmd+\\"), "Ctrl+\\");
        }
        assert_eq!(label("esc"), "Esc");
        assert_eq!(label("tab"), "Tab");
    }

    #[test]
    fn matches_modifiers_and_case() {
        let map = KeyMap::default();
        let ctrl_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        assert!(map.matches("settings", &Key::Character("k".into()), ctrl_shift));
        assert!(map.matches("settings", &Key::Character("K".into()), ctrl_shift));
        assert!(!map.matches("settings", &Key::Character("k".into()), Modifiers::COMMAND));
        assert!(!map.matches("settings", &Key::Character("k".into()), Modifiers::empty()));

        assert!(map.matches("close", &Key::Named(Named::Escape), Modifiers::empty()));
        assert!(!map.matches("close", &Key::Named(Named::Tab), Modifiers::empty()));
        assert!(map.matches("approve", &Key::Character("a".into()), Modifiers::empty()));
        assert!(!map.matches("approve", &Key::Character("a".into()), Modifiers::COMMAND));
    }

    #[test]
    fn config_overrides_default_and_detects_conflicts() {
        let dir = std::env::temp_dir().join(format!("jita-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shortcuts.toml");
        std::fs::write(
            &path,
            "[shortcuts]\nmulti_node = \"ctrl+alt+m\"\nnew_session = \"ctrl+alt+m\"\n",
        )
        .unwrap();

        let map = KeyMap::load_from(&path);
        assert!(map.error.is_none(), "{:?}", map.error);
        assert_eq!(map.effective("multi_node"), "ctrl+alt+m");
        assert!(map.is_overridden("multi_node"));
        assert!(!map.is_overridden("settings"));
        assert!(map.matches(
            "multi_node",
            &Key::Character("m".into()),
            Modifiers::COMMAND | Modifiers::ALT
        ));
        assert!(!map.matches(
            "multi_node",
            &Key::Character("m".into()),
            Modifiers::COMMAND | Modifiers::SHIFT
        ));
        let conflicts = map.conflicts();
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].first, "multi_node");
        assert_eq!(conflicts[0].second, "new_session");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_config_reports_error_instead_of_silently_resetting() {
        let dir = std::env::temp_dir().join(format!("jita-keys-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shortcuts.toml");
        std::fs::write(&path, "this is not toml [[[").unwrap();
        let map = KeyMap::load_from(&path);
        assert!(map.error.is_some());
        // 解析失败时仍保留默认绑定，界面不至于失去快捷键
        assert!(map.matches(
            "settings",
            &Key::Character("k".into()),
            Modifiers::COMMAND | Modifiers::SHIFT
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
