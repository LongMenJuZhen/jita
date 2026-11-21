//! hooks（对齐 opencode `core/plugin/hooks.ts` 的域化事件总线：
//! `session` / `tool` / `permission` / `shell` 等域，register/trigger/has）。
//! 反馈字符串注入模型上下文；事件总线不持久化（真相仍在会话日志）。

use std::sync::{Arc, Mutex};

/// 插件 hook 域（对齐 opencode `plugin/hooks.ts` 的 Domains）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookDomain {
    Session,
    Message,
    Permission,
    Tool,
    Shell,
    File,
    Command,
    /// 对齐 opencode 的 `aisdk` 域（模型请求/响应）
    Model,
}

impl HookDomain {
    pub fn as_str(self) -> &'static str {
        match self {
            HookDomain::Session => "session",
            HookDomain::Message => "message",
            HookDomain::Permission => "permission",
            HookDomain::Tool => "tool",
            HookDomain::Shell => "shell",
            HookDomain::File => "file",
            HookDomain::Command => "command",
            HookDomain::Model => "model",
        }
    }

    pub fn all() -> [HookDomain; 8] {
        [
            HookDomain::Session,
            HookDomain::Message,
            HookDomain::Permission,
            HookDomain::Tool,
            HookDomain::Shell,
            HookDomain::File,
            HookDomain::Command,
            HookDomain::Model,
        ]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookEvent {
    // tool 域
    ToolBefore { name: String },
    ToolAfter { name: String, output_len: usize },
    // permission 域
    PermissionAsked { action: String, resource: String },
    PermissionReplied { action: String, resource: String, reply: String },
    // session 域
    SessionCreated { session_id: String },
    SessionIdle { session_id: String },
    Compacted { chars: usize },
    TitleGenerated { title: String },
    SummaryGenerated { chars: usize },
    // message 域
    MessageUpdated { role: String },
    // file 域
    FileEdited { path: String },
    // command 域
    CommandExecuted { name: String },
    // shell 域
    ShellEnv { command: String, cwd: String },
    // model（aisdk）域
    ModelRequest { model: String },
    ModelResponse { model: String, chars: usize },
}

impl HookEvent {
    pub fn domain(&self) -> HookDomain {
        match self {
            HookEvent::ToolBefore { .. } | HookEvent::ToolAfter { .. } => HookDomain::Tool,
            HookEvent::PermissionAsked { .. } | HookEvent::PermissionReplied { .. } => {
                HookDomain::Permission
            }
            HookEvent::SessionCreated { .. }
            | HookEvent::SessionIdle { .. }
            | HookEvent::Compacted { .. }
            | HookEvent::TitleGenerated { .. }
            | HookEvent::SummaryGenerated { .. } => HookDomain::Session,
            HookEvent::MessageUpdated { .. } => HookDomain::Message,
            HookEvent::FileEdited { .. } => HookDomain::File,
            HookEvent::CommandExecuted { .. } => HookDomain::Command,
            HookEvent::ShellEnv { .. } => HookDomain::Shell,
            HookEvent::ModelRequest { .. } | HookEvent::ModelResponse { .. } => HookDomain::Model,
        }
    }
}

pub trait Hook: Send + Sync {
    fn on_event(&self, event: &HookEvent) -> Option<String>;
}

/// 默认 hook：把关键事件变成简短反馈（模型可见）。
pub struct DefaultHook;

impl Hook for DefaultHook {
    fn on_event(&self, event: &HookEvent) -> Option<String> {
        match event {
            HookEvent::PermissionAsked { action, resource } => Some(format!(
                "权限询问：{action} / {resource}（等待用户批准）"
            )),
            HookEvent::Compacted { chars } => {
                Some(format!("上下文已压缩，保留约 {chars} 字符"))
            }
            HookEvent::ToolAfter { name, output_len } if *output_len > 20_000 => {
                Some(format!("{name} 输出较大（{output_len} 字符），已截断"))
            }
            _ => None,
        }
    }
}

/// 文档 15 阶段 O：会话/权限生命周期 hook。给此前只存在于枚举/单测的 4 个事件
/// （PermissionReplied / SessionIdle / TitleGenerated / SummaryGenerated）产出可见反馈，
/// 对齐 opencode 的 plugin 回调。运行时与独立 CLI 命令都用同一个 hook。
pub struct LifecycleHook;

impl Hook for LifecycleHook {
    fn on_event(&self, event: &HookEvent) -> Option<String> {
        match event {
            HookEvent::PermissionReplied { action, resource, reply } => {
                Some(format!("权限回复 {action}/{resource}：{reply}"))
            }
            HookEvent::SessionIdle { session_id } => {
                Some(format!("会话 {session_id} 进入空闲"))
            }
            HookEvent::TitleGenerated { title } => Some(format!("标题已生成：{title}")),
            HookEvent::SummaryGenerated { chars } => {
                Some(format!("摘要已生成（{chars} 字符）"))
            }
            _ => None,
        }
    }
}

/// 文档 15 阶段 O：独立 CLI 命令（title/summary/compact/permission reply）不在
/// GDK 会话循环里，但真实动作发生时也应触发对应 hook 事件。返回结构化记录供命令
/// 输出作可见证据（事件名 / 域 / 全部注册 hook 的反馈）。
#[derive(Clone, Debug)]
pub struct StandaloneHook {
    pub event: String,
    pub domain: String,
    pub feedback: Vec<String>,
}

pub fn fire_standalone(event: &HookEvent) -> StandaloneHook {
    let mut bus = HookBus::with_defaults();
    bus.add(Box::new(LifecycleHook));
    let feedback = bus.fire(event);
    StandaloneHook {
        event: format!("{event:?}"),
        domain: event.domain().as_str().to_owned(),
        feedback,
    }
}

struct Registered {
    /// None = 订阅所有域（等价于 opencode 未指定 providerID 的全局回调）
    domain: Option<HookDomain>,
    hook: Box<dyn Hook>,
}

#[derive(Default)]
pub struct HookBus {
    hooks: Vec<Registered>,
    log: Arc<Mutex<Vec<String>>>,
}

impl HookBus {
    pub fn new() -> Self {
        Self {
            hooks: Vec::new(),
            log: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn with_defaults() -> Self {
        let mut bus = Self::new();
        bus.add(Box::new(DefaultHook));
        bus
    }

    /// 全局注册（所有域）。保持向后兼容。
    pub fn add(&mut self, hook: Box<dyn Hook>) {
        self.register(None, hook);
    }

    /// 按域注册；`None` 表示全局。对齐 opencode `register(domain, name, cb)`。
    pub fn register(&mut self, domain: Option<HookDomain>, hook: Box<dyn Hook>) {
        self.hooks.push(Registered { domain, hook });
    }

    /// 是否有能处理该域的回调（对齐 opencode `has(domain, name)`）。
    pub fn has(&self, domain: HookDomain) -> bool {
        self.hooks
            .iter()
            .any(|r| r.domain.is_none() || r.domain == Some(domain))
    }

    /// 按事件域分发，返回所有非空反馈，并记录到内存日志。
    pub fn fire(&self, event: &HookEvent) -> Vec<String> {
        let domain = event.domain();
        let mut feedback = Vec::new();
        for r in &self.hooks {
            if r.domain.is_none() || r.domain == Some(domain) {
                if let Some(text) = r.hook.on_event(event) {
                    feedback.push(text);
                }
            }
        }
        self.log
            .lock()
            .unwrap()
            .push(format!("{}.{event:?} => {} 条反馈", domain.as_str(), feedback.len()));
        feedback
    }

    pub fn event_log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fire_standalone_covers_lifecycle_events_with_feedback() {
        let cases = [
            (HookEvent::PermissionReplied {
                action: "read".into(), resource: "*.env".into(), reply: "once".into(),
            }, "PermissionReplied"),
            (HookEvent::SessionIdle { session_id: "s1".into() }, "SessionIdle"),
            (HookEvent::TitleGenerated { title: "t".into() }, "TitleGenerated"),
            (HookEvent::SummaryGenerated { chars: 12 }, "SummaryGenerated"),
        ];
        for (ev, needle) in cases {
            let hk = fire_standalone(&ev);
            assert!(hk.event.contains(needle), "{}", hk.event);
            assert!(!hk.domain.is_empty());
            assert!(!hk.feedback.is_empty(), "{needle} 应有可见反馈");
        }
    }

    #[test]
    fn default_hook_gives_feedback_for_permission_and_compaction() {
        let bus = HookBus::with_defaults();
        let fb = bus.fire(&HookEvent::PermissionAsked {
            action: "shell".into(),
            resource: "rm -rf /".into(),
        });
        assert_eq!(fb.len(), 1);
        assert!(fb[0].contains("权限询问"));
        let fb = bus.fire(&HookEvent::Compacted { chars: 1234 });
        assert!(fb[0].contains("压缩"));
        assert!(bus.fire(&HookEvent::ToolBefore { name: "read".into() }).is_empty());
        assert_eq!(bus.event_log().len(), 3);
    }

    #[test]
    fn custom_hook_can_inject_feedback() {
        struct Always;
        impl Hook for Always {
            fn on_event(&self, _: &HookEvent) -> Option<String> {
                Some("custom".into())
            }
        }
        let mut bus = HookBus::new();
        bus.add(Box::new(Always));
        assert_eq!(
            bus.fire(&HookEvent::TitleGenerated { title: "t".into() }),
            vec!["custom".to_owned()]
        );
    }

    #[test]
    fn domain_scoped_registration_and_has() {
        struct Tagged(&'static str);
        impl Hook for Tagged {
            fn on_event(&self, _: &HookEvent) -> Option<String> {
                Some(self.0.into())
            }
        }
        let mut bus = HookBus::new();
        bus.register(Some(HookDomain::File), Box::new(Tagged("file-hook")));
        bus.register(Some(HookDomain::Shell), Box::new(Tagged("shell-hook")));
        assert!(bus.has(HookDomain::File));
        assert!(bus.has(HookDomain::Shell));
        assert!(!bus.has(HookDomain::Tool));
        // file 事件只触发 file 域回调
        let fb = bus.fire(&HookEvent::FileEdited { path: "a.rs".into() });
        assert_eq!(fb, vec!["file-hook".to_owned()]);
        // shell 事件只触发 shell 域回调
        let fb = bus.fire(&HookEvent::ShellEnv {
            command: "ls".into(),
            cwd: "/tmp".into(),
        });
        assert_eq!(fb, vec!["shell-hook".to_owned()]);
        // tool 域没有回调 → 空
        assert!(bus.fire(&HookEvent::ToolBefore { name: "read".into() }).is_empty());
    }

    #[test]
    fn global_hook_receives_every_domain() {
        struct Global;
        impl Hook for Global {
            fn on_event(&self, _: &HookEvent) -> Option<String> {
                Some("g".into())
            }
        }
        let mut bus = HookBus::new();
        bus.add(Box::new(Global));
        for d in HookDomain::all() {
            assert!(bus.has(d));
        }
        assert_eq!(
            bus.fire(&HookEvent::SessionIdle { session_id: "s1".into() }),
            vec!["g".to_owned()]
        );
        assert_eq!(
            bus.fire(&HookEvent::ModelRequest { model: "m".into() }),
            vec!["g".to_owned()]
        );
    }

    #[test]
    fn every_event_maps_to_a_domain() {
        let events = vec![
            HookEvent::ToolBefore { name: "x".into() },
            HookEvent::ToolAfter { name: "x".into(), output_len: 1 },
            HookEvent::PermissionAsked { action: "a".into(), resource: "r".into() },
            HookEvent::PermissionReplied { action: "a".into(), resource: "r".into(), reply: "once".into() },
            HookEvent::SessionCreated { session_id: "s".into() },
            HookEvent::SessionIdle { session_id: "s".into() },
            HookEvent::Compacted { chars: 1 },
            HookEvent::TitleGenerated { title: "t".into() },
            HookEvent::SummaryGenerated { chars: 1 },
            HookEvent::MessageUpdated { role: "user".into() },
            HookEvent::FileEdited { path: "a".into() },
            HookEvent::CommandExecuted { name: "c".into() },
            HookEvent::ShellEnv { command: "ls".into(), cwd: "/".into() },
            HookEvent::ModelRequest { model: "m".into() },
            HookEvent::ModelResponse { model: "m".into(), chars: 1 },
        ];
        for e in &events {
            assert!(HookDomain::all().contains(&e.domain()));
        }
    }
}
