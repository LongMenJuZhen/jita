//! Zed 风格 keymap：JSON 数组、context 表达式、多键 chord、平台块、
//! `null` 禁用、后定义/更具体者优先、冲突检测。
//!
//! 文件：`~/.config/jita/keymap.json`（与 `provider.toml` 同目录；
//! `JITA_KEYMAP` 可直接指定）。格式对齐 Zed 的核心子集：
//!
//! ```json
//! [
//!   { "bindings": { "secondary-shift-m": "settings.multi_node" } },
//!   { "context": "Settings", "bindings": { "secondary-w": "settings.close" } },
//!   { "context": "Global", "bindings": {
//!       "linux": { "secondary-shift-m": "settings.multi_node" },
//!       "macos": { "cmd-shift-m": "settings.multi_node" }
//!   } }
//! ]
//! ```
//!
//! 诚实边界（相对 Zed，不支持的部分如实标注）：
//! - context 只支持 `Global` / `Sessions` / `Settings` / `Overlay` 四个原子，
//!   以及 `!` / `&&` / `||` / 括号；不支持 Zed 的上下文树（`>`）、属性（`os == macos`）。
//! - 平台差异用 `"linux"` / `"macos"` / `"windows"` 块表达（与 Zed 一致）。
//! - 不支持 `fn-`、`use_key_equivalents`、`SendKeystrokes`、动作参数。
//! - 前缀冲突时等待 1 秒（与 Zed 一致），不做可配置超时。

use iced::keyboard::key::Named;
use iced::keyboard::{Key, Modifiers};
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 前缀冲突、chord 等待的默认超时（Zed 也是 1 秒）。
pub const CHORD_TIMEOUT: Duration = Duration::from_millis(1000);

/// 可绑定动作：`id` 用于 keymap.json 与代码分派。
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
pub const DEFAULT_BINDINGS: &[(&str, &str, &str)] = &[
    ("settings.open", "Global", "secondary-shift-k"),
    ("settings.multi_node", "Global", "secondary-shift-m"),
    ("settings.close", "Global", "esc"),
    ("agent.select", "Global", "secondary-shift-a"),
    ("session.new", "Global", "secondary-n"),
    ("session.stop", "Sessions", "secondary-."),
    // 裸字符键会与输入冲突（jita 暂不感知输入框焦点），默认一律带修饰键；
    // 不用 Ctrl+Enter（composer 的 Enter 会发送），改用 Ctrl+Alt+A/R。
    ("session.approve", "Sessions && !Overlay", "secondary-alt-a"),
    ("session.reject", "Sessions && !Overlay", "secondary-alt-r"),
    ("inspector.toggle", "Global", "secondary-\\"),
    ("completion.tab", "Sessions && !Overlay", "tab"),
];

/// 可用的 context 原子。
pub const CONTEXTS: &[&str] = &["Global", "Sessions", "Settings", "Overlay"];

// ---------------------------------------------------------------- 按键与 chord

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stroke {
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

impl Stroke {
    /// 解析单个组合键：`ctrl-shift-k` / `secondary-enter` / `tab` / `ctrl++`。
    /// 同时兼容旧的 `+` 分隔写法。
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
        // 非 macOS 上 secondary 就是 Ctrl，统一成一个位，避免「同一个键匹配不上」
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

    /// 把 iced 的实际按键转换成规范 Stroke；纯修饰键 / 不支持的键返回 None。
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord(pub Vec<Stroke>);

impl Chord {
    /// 解析空格分隔的 chord：`ctrl-k ctrl-m`、`esc`、`tab`。
    pub fn parse(spec: &str) -> Option<Self> {
        let strokes: Option<Vec<Stroke>> =
            spec.split_whitespace().map(Stroke::parse).collect();
        let strokes = strokes?;
        if strokes.is_empty() {
            None
        } else {
            Some(Self(strokes))
        }
    }

    pub fn label(&self) -> String {
        self.0
            .iter()
            .map(Stroke::label)
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn is_prefix_of(&self, other: &Chord) -> bool {
        self.0.len() <= other.0.len() && self.0.iter().zip(&other.0).all(|(a, b)| a == b)
    }

    pub fn is_strict_prefix_of(&self, other: &Chord) -> bool {
        self.0.len() < other.0.len() && self.is_prefix_of(other)
    }
}

// ---------------------------------------------------------------- context 表达式

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ctx {
    Atom(String),
    Not(Box<Ctx>),
    And(Box<Ctx>, Box<Ctx>),
    Or(Box<Ctx>, Box<Ctx>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Not,
    And,
    Or,
    LParen,
    RParen,
}

fn tokenize(s: &str) -> Option<Vec<Tok>> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' | '\n' => i += 1,
            '!' => {
                out.push(Tok::Not);
                i += 1;
            }
            '(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            '&' => {
                if chars.get(i + 1) == Some(&'&') {
                    out.push(Tok::And);
                    i += 2;
                } else {
                    return None;
                }
            }
            '|' => {
                if chars.get(i + 1) == Some(&'|') {
                    out.push(Tok::Or);
                    i += 2;
                } else {
                    return None;
                }
            }
            c if c.is_alphanumeric() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                out.push(Tok::Ident(chars[start..i].iter().collect()));
            }
            _ => return None,
        }
    }
    Some(out)
}

fn parse_atom(tokens: &[Tok], pos: &mut usize) -> Option<Ctx> {
    match tokens.get(*pos)? {
        Tok::Not => {
            *pos += 1;
            Some(Ctx::Not(Box::new(parse_atom(tokens, pos)?)))
        }
        Tok::LParen => {
            *pos += 1;
            let e = parse_or(tokens, pos)?;
            if tokens.get(*pos) != Some(&Tok::RParen) {
                return None;
            }
            *pos += 1;
            Some(e)
        }
        Tok::Ident(s) => {
            *pos += 1;
            Some(Ctx::Atom(s.clone()))
        }
        _ => None,
    }
}

fn parse_and(tokens: &[Tok], pos: &mut usize) -> Option<Ctx> {
    let mut left = parse_atom(tokens, pos)?;
    while tokens.get(*pos) == Some(&Tok::And) {
        *pos += 1;
        let right = parse_atom(tokens, pos)?;
        left = Ctx::And(Box::new(left), Box::new(right));
    }
    Some(left)
}

fn parse_or(tokens: &[Tok], pos: &mut usize) -> Option<Ctx> {
    let mut left = parse_and(tokens, pos)?;
    while tokens.get(*pos) == Some(&Tok::Or) {
        *pos += 1;
        let right = parse_and(tokens, pos)?;
        left = Ctx::Or(Box::new(left), Box::new(right));
    }
    Some(left)
}

impl Ctx {
    pub fn parse(s: &str) -> Option<Self> {
        let tokens = tokenize(s)?;
        if tokens.is_empty() {
            return None;
        }
        let mut pos = 0;
        let expr = parse_or(&tokens, &mut pos)?;
        if pos != tokens.len() {
            return None;
        }
        Some(expr)
    }

    fn atoms(&self, out: &mut Vec<String>) {
        match self {
            Ctx::Atom(a) => out.push(a.clone()),
            Ctx::Not(e) => e.atoms(out),
            Ctx::And(a, b) | Ctx::Or(a, b) => {
                a.atoms(out);
                b.atoms(out);
            }
        }
    }

    pub fn matches(&self, active: &[&str]) -> bool {
        match self {
            Ctx::Atom(a) if a == "Global" => true,
            Ctx::Atom(a) => active.contains(&a.as_str()),
            Ctx::Not(e) => !e.matches(active),
            Ctx::And(a, b) => a.matches(active) && b.matches(active),
            Ctx::Or(a, b) => a.matches(active) || b.matches(active),
        }
    }

    /// 越具体优先级越高（Global 不计分，`!X` 不计分）。
    pub fn specificity(&self) -> usize {
        match self {
            Ctx::Atom(a) if a == "Global" => 0,
            Ctx::Atom(_) => 1,
            Ctx::Not(_) => 0,
            Ctx::And(a, b) | Ctx::Or(a, b) => a.specificity() + b.specificity(),
        }
    }
}

// ---------------------------------------------------------------- 规则与 keymap

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Builtin,
    User,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub context: Option<Ctx>,
    pub chord: Chord,
    /// `None` = Zed 风格的 `null`（禁用）
    pub action: Option<String>,
    pub source: Source,
    pub index: usize,
}

impl Rule {
    pub fn context_label(&self) -> String {
        match &self.context {
            None => "Global".into(),
            Some(c) => format_ctx(c),
        }
    }

    fn specificity(&self, active: &[&str]) -> usize {
        if !self.context.as_ref().map(|c| c.matches(active)).unwrap_or(true) {
            return 0;
        }
        let base = self.context.as_ref().map(Ctx::specificity).unwrap_or(0);
        let matched_atoms = self
            .context
            .as_ref()
            .map(|c| {
                let mut atoms = Vec::new();
                c.atoms(&mut atoms);
                atoms
                    .iter()
                    .filter(|a| *a != "Global" && active.contains(&a.as_str()))
                    .count()
            })
            .unwrap_or(0);
        base + matched_atoms
    }

    fn active(&self, active: &[&str]) -> bool {
        self.context
            .as_ref()
            .map(|c| c.matches(active))
            .unwrap_or(true)
    }
}

fn format_ctx(ctx: &Ctx) -> String {
    match ctx {
        Ctx::Atom(a) => a.clone(),
        Ctx::Not(e) => format!("!{}", format_ctx(e)),
        Ctx::And(a, b) => format!("{} && {}", format_ctx(a), format_ctx(b)),
        Ctx::Or(a, b) => format!("({} || {})", format_ctx(a), format_ctx(b)),
    }
}

/// 一次按键输入的解析结果。
#[derive(Debug)]
pub enum Resolution<'a> {
    /// 没有任何规则匹配（按键交给输入框等）
    None,
    /// 有更长 chord 以当前序列为前缀，等待（1 秒超时）
    Pending,
    /// 精确匹配且没有更长 chord，立即执行
    Execute(&'a Rule),
}

#[derive(Deserialize)]
struct RawEntry {
    context: Option<String>,
    #[serde(default)]
    bindings: serde_json::Map<String, Value>,
}

#[derive(Default)]
pub struct KeyMap {
    pub rules: Vec<Rule>,
    pub error: Option<String>,
    pub unknown_actions: Vec<String>,
    pub unknown_contexts: Vec<String>,
}

fn platform_matches(name: &str) -> bool {
    match name {
        "linux" => cfg!(target_os = "linux"),
        "macos" => cfg!(target_os = "macos"),
        "windows" => cfg!(target_os = "windows"),
        _ => false,
    }
}

impl KeyMap {
    /// `JITA_KEYMAP` > 与 provider.toml 同目录的 `keymap.json`。
    pub fn path() -> PathBuf {
        if let Some(p) = std::env::var_os("JITA_KEYMAP") {
            return PathBuf::from(p);
        }
        jita_protocol::provider_config_path()
            .parent()
            .map(|p| p.join("keymap.json"))
            .unwrap_or_else(|| PathBuf::from("keymap.json"))
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    fn builtin_rules() -> Vec<Rule> {
        let mut rules = Vec::new();
        let mut index = 0;
        for (action, context, spec) in DEFAULT_BINDINGS {
            let Some(chord) = Chord::parse(spec) else {
                continue;
            };
            let context = if *context == "Global" {
                None
            } else {
                Ctx::parse(context)
            };
            rules.push(Rule {
                context: context.clone(),
                chord,
                action: Some((*action).to_string()),
                source: Source::Builtin,
                index,
            });
            index += 1;
            // 数字会话切换：Alt+1…Alt+9（避开输入框里的裸数字）
            if *action == "session.select_digit" {
                for n in 1..=9 {
                    if let Some(chord) = Chord::parse(&format!("alt-{n}")) {
                        rules.push(Rule {
                            context: context.clone(),
                            chord,
                            action: Some((*action).to_string()),
                            source: Source::Builtin,
                            index,
                        });
                        index += 1;
                    }
                }
            }
        }
        // session.select_digit 不在 DEFAULT_BINDINGS 里时也补上 9 条
        if !rules
            .iter()
            .any(|r| r.action.as_deref() == Some("session.select_digit"))
        {
            let context = Ctx::parse("Sessions && !Overlay");
            for n in 1..=9 {
                if let Some(chord) = Chord::parse(&format!("alt-{n}")) {
                    rules.push(Rule {
                        context: context.clone(),
                        chord,
                        action: Some("session.select_digit".into()),
                        source: Source::Builtin,
                        index,
                    });
                    index += 1;
                }
            }
        }
        rules
    }

    pub fn load_from(path: &Path) -> Self {
        let mut map = KeyMap {
            rules: Self::builtin_rules(),
            ..Default::default()
        };
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => return map,
        };
        let entries: Vec<RawEntry> = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                map.error = Some(format!("{} 解析失败：{e}", path.display()));
                return map;
            }
        };
        let mut index = map.rules.len();
        for entry in &entries {
            let context = match &entry.context {
                None => None,
                Some(s) => match Ctx::parse(s) {
                    Some(c) => Some(c),
                    None => {
                        map.error
                            .get_or_insert_with(|| format!("无效 context：{s}"));
                        continue;
                    }
                },
            };
            Self::collect_bindings(
                &mut map,
                context.as_ref(),
                &entry.bindings,
                &mut index,
            );
        }
        let mut problems = Vec::new();
        for r in &map.rules {
            if let Some(c) = &r.context {
                let mut atoms = Vec::new();
                c.atoms(&mut atoms);
                for a in atoms {
                    if !CONTEXTS.contains(&a.as_str()) {
                        problems.push(a);
                    }
                }
            }
        }
        map.unknown_contexts = problems;
        map.unknown_contexts.sort();
        map.unknown_contexts.dedup();
        map.unknown_actions.sort();
        map.unknown_actions.dedup();
        map
    }

    fn collect_bindings(
        map: &mut KeyMap,
        context: Option<&Ctx>,
        bindings: &serde_json::Map<String, Value>,
        index: &mut usize,
    ) {
        for (key, value) in bindings {
            if matches!(key.as_str(), "linux" | "macos" | "windows") {
                if let Value::Object(inner) = value {
                    if platform_matches(key) {
                        Self::collect_bindings(map, context, inner, index);
                    }
                    continue;
                }
            }
            let Some(chord) = Chord::parse(key) else {
                map.error
                    .get_or_insert_with(|| format!("无效按键：{key}"));
                continue;
            };
            match value {
                Value::Null => {
                    map.rules.push(Rule {
                        context: context.cloned(),
                        chord,
                        action: None,
                        source: Source::User,
                        index: *index,
                    });
                    *index += 1;
                }
                Value::String(act) => {
                    if action(act).is_none() {
                        map.unknown_actions.push(act.clone());
                    }
                    map.rules.push(Rule {
                        context: context.cloned(),
                        chord,
                        action: Some(act.clone()),
                        source: Source::User,
                        index: *index,
                    });
                    *index += 1;
                }
                Value::Object(_) => {}
                _ => {}
            }
        }
    }

    /// 当前按键序列的解析：前缀 → 等待；精确且无更长 → 执行。
    pub fn resolve<'a>(&'a self, active: &[&str], chord: &Chord) -> Resolution<'a> {
        let mut exact: Option<&Rule> = None;
        let mut longer = false;
        for rule in &self.rules {
            if !rule.active(active) {
                continue;
            }
            if rule.chord == *chord {
                exact = Some(match exact {
                    None => rule,
                    Some(prev) => {
                        if (rule.specificity(active), rule.index)
                            >= (prev.specificity(active), prev.index)
                        {
                            rule
                        } else {
                            prev
                        }
                    }
                });
            } else if chord.is_strict_prefix_of(&rule.chord) {
                // 当前序列是规则 chord 的前缀 → 还有更长匹配
                longer = true;
            }
        }
        if exact.is_some() && longer {
            Resolution::Pending
        } else if let Some(rule) = exact {
            Resolution::Execute(rule)
        } else if longer {
            Resolution::Pending
        } else {
            Resolution::None
        }
    }

    /// 超时后执行精确匹配（若有）。
    pub fn exact<'a>(&'a self, active: &[&str], chord: &Chord) -> Option<&'a Rule> {
        let mut best: Option<&Rule> = None;
        for rule in &self.rules {
            if !rule.active(active) || rule.chord != *chord {
                continue;
            }
            best = Some(match best {
                None => rule,
                Some(prev) => {
                    if (rule.specificity(active), rule.index)
                        >= (prev.specificity(active), prev.index)
                    {
                        rule
                    } else {
                        prev
                    }
                }
            });
        }
        best
    }

    pub fn rules_for<'a>(&'a self, action: &str) -> Vec<&'a Rule> {
        self.rules
            .iter()
            .filter(|r| r.action.as_deref() == Some(action))
            .collect()
    }

    /// 该 action 的生效规则（最后定义者优先）。
    pub fn effective_rule<'a>(&'a self, action: &str) -> Option<&'a Rule> {
        self.rules
            .iter()
            .filter(|r| r.action.as_deref() == Some(action))
            .max_by_key(|r| r.index)
    }

    /// 状态带/文案用：生效 chord 的平台标签；禁用返回「已禁用」，没有返回「未绑定」。
    pub fn label(&self, action_id: &str) -> String {
        match self.effective_rule(action_id) {
            Some(r) if r.action.is_some() => r.chord.label(),
            Some(_) => "已禁用".into(),
            None => "未绑定".into(),
        }
    }

    pub fn is_overridden(&self, action_id: &str) -> bool {
        self.effective_rule(action_id)
            .map(|r| r.source == Source::User)
            .unwrap_or(false)
    }

    /// 这条规则是否被同 context、同 chord 的更高优先级 `null` 规则禁用。
    pub fn is_disabled(&self, rule: &Rule) -> bool {
        self.rules.iter().any(|r| {
            r.index > rule.index
                && r.action.is_none()
                && r.chord == rule.chord
                && r.context_label() == rule.context_label()
        })
    }

    /// 冲突：同 context + 同 chord 的用户规则；以及同 context 的前缀冲突。
    pub fn conflicts(&self) -> Vec<Conflict> {
        let mut out = Vec::new();
        for (i, a) in self.rules.iter().enumerate() {
            for b in self.rules.iter().skip(i + 1) {
                if a.context_label() != b.context_label() {
                    continue;
                }
                if a.chord == b.chord {
                    // 用户覆盖默认 / null 禁用默认都是正常覆盖，不算冲突；
                    // 只有两条用户 action 抢同一个 chord 才提示。
                    let real_conflict = a.source == Source::User
                        && b.source == Source::User
                        && a.action.is_some()
                        && b.action.is_some();
                    if real_conflict {
                        out.push(Conflict {
                            kind: ConflictKind::Duplicate,
                            first: a.index,
                            second: b.index,
                            chord: a.chord.label(),
                        });
                    }
                } else if a.chord.is_strict_prefix_of(&b.chord)
                    || b.chord.is_strict_prefix_of(&a.chord)
                {
                    out.push(Conflict {
                        kind: ConflictKind::Prefix,
                        first: a.index,
                        second: b.index,
                        chord: if a.chord.0.len() < b.chord.0.len() {
                            a.chord.label()
                        } else {
                            b.chord.label()
                        },
                    });
                }
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    /// 同一 context 下同一个 chord 定义了两次（后者生效）
    Duplicate,
    /// 一个 chord 是另一个的前缀（触发 1 秒等待）
    Prefix,
}

#[derive(Clone, Debug)]
pub struct Conflict {
    pub kind: ConflictKind,
    pub first: usize,
    pub second: usize,
    pub chord: String,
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
        let path = dir.join("keymap.json");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        path
    }

    #[test]
    fn chord_parses_single_and_sequences() {
        let one = Chord::parse("secondary-shift-k").unwrap();
        assert_eq!(one.0.len(), 1);
        if cfg!(target_os = "macos") {
            assert!(one.0[0].secondary);
        } else {
            assert!(one.0[0].ctrl, "Linux 上 secondary 并入 Ctrl");
        }
        assert!(one.0[0].shift);
        assert_eq!(one.0[0].key, "k");

        let seq = Chord::parse("ctrl-k ctrl-m").unwrap();
        assert_eq!(seq.0.len(), 2);
        assert_eq!(seq.label(), "Ctrl+K Ctrl+M");

        let esc = Chord::parse("esc").unwrap();
        assert_eq!(esc.0[0].key, "esc");
        assert_eq!(esc.label(), "Esc");

        // 旧写法兼容
        let plus = Chord::parse("ctrl+shift+m").unwrap();
        assert_eq!(plus.0[0].key, "m");
        assert!(plus.0[0].ctrl || plus.0[0].secondary);
        assert!(plus.0[0].shift);
    }

    #[test]
    fn context_expressions_parse_and_match() {
        let active = ["Global", "Sessions"];
        assert!(Ctx::parse("Global").unwrap().matches(&active));
        assert!(Ctx::parse("Sessions").unwrap().matches(&active));
        assert!(!Ctx::parse("Settings").unwrap().matches(&active));
        assert!(Ctx::parse("Sessions && !Overlay").unwrap().matches(&active));
        assert!(!Ctx::parse("Settings || Overlay").unwrap().matches(&active));
        assert!(Ctx::parse("(Sessions || Settings) && !Overlay")
            .unwrap()
            .matches(&active));
        assert_eq!(
            Ctx::parse("Sessions && !Overlay")
                .unwrap()
                .specificity(),
            1
        );
    }

    #[test]
    fn user_binding_overrides_default_and_null_disables() {
        let path = temp_keymap(
            "override",
            r#"[
              { "bindings": { "ctrl-alt-m": "settings.multi_node" } },
              { "context": "Global", "bindings": { "secondary-shift-k": null } }
            ]"#,
        );
        let map = KeyMap::load_from(&path);
        assert!(map.error.is_none(), "{:?}", map.error);

        let active = ["Global", "Sessions"];
        let chord = Chord::parse("ctrl-alt-m").unwrap();
        let rule = map.exact(&active, &chord).expect("应有用户规则");
        assert_eq!(rule.action.as_deref(), Some("settings.multi_node"));
        assert_eq!(rule.source, Source::User);

        // 默认 Ctrl+Shift+K 被 null 覆盖 → 解析到禁用规则
        let chord = Chord::parse("secondary-shift-k").unwrap();
        let rule = map.exact(&active, &chord).expect("应有禁用规则");
        assert!(rule.action.is_none(), "null 应禁用默认绑定");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn platform_blocks_expand_for_current_os() {
        let path = temp_keymap(
            "platform",
            r#"[
              { "context": "Global", "bindings": {
                  "linux": { "ctrl-alt-p": "session.new" },
                  "macos": { "cmd-alt-p": "session.new" }
              } }
            ]"#,
        );
        let map = KeyMap::load_from(&path);
        let active = ["Global", "Sessions"];
        let spec = if cfg!(target_os = "macos") {
            "cmd-alt-p"
        } else {
            "ctrl-alt-p"
        };
        let rule = map
            .exact(&active, &Chord::parse(spec).unwrap())
            .expect("当前平台应有规则");
        assert_eq!(rule.action.as_deref(), Some("session.new"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn chord_prefix_waits_then_times_out() {
        let path = temp_keymap(
            "chord",
            r#"[
              { "context": "Global", "bindings": {
                  "ctrl-k": "session.new",
                  "ctrl-k ctrl-m": "settings.multi_node"
              } }
            ]"#,
        );
        let map = KeyMap::load_from(&path);
        let active = ["Global", "Sessions"];
        let first = Chord::parse("ctrl-k").unwrap();
        assert!(matches!(map.resolve(&active, &first), Resolution::Pending));
        let full = Chord::parse("ctrl-k ctrl-m").unwrap();
        match map.resolve(&active, &full) {
            Resolution::Execute(r) => {
                assert_eq!(r.action.as_deref(), Some("settings.multi_node"))
            }
            other => panic!("应为 Execute，实际 {other:?}"),
        }
        // 超时走 exact 仍然能执行前缀动作
        let rule = map.exact(&active, &first).expect("前缀应有精确规则");
        assert_eq!(rule.action.as_deref(), Some("session.new"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn conflicts_and_bad_config_are_reported() {
        let path = temp_keymap(
            "conflict",
            r#"[
              { "bindings": { "ctrl-alt-x": "session.new" } },
              { "bindings": { "ctrl-alt-x": "session.stop" } }
            ]"#,
        );
        let map = KeyMap::load_from(&path);
        let conflicts = map.conflicts();
        assert!(
            conflicts.iter().any(|c| c.kind == ConflictKind::Duplicate),
            "{conflicts:?}"
        );

        let bad = temp_keymap("bad", "{not json");
        let map = KeyMap::load_from(&bad);
        assert!(map.error.is_some(), "坏 JSON 应报错");
        // 坏配置时默认绑定仍可用
        assert!(map
            .exact(
                &["Global", "Sessions"],
                &Chord::parse("secondary-shift-m").unwrap()
            )
            .is_some());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let _ = std::fs::remove_dir_all(bad.parent().unwrap());
    }
}
