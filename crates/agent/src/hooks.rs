//! hooks（对齐 opencode `core/plugin/hooks.ts` 的
//! `tool.execute.before/after`、permission、compaction、title 事件）。
//! 反馈字符串会注入模型上下文；事件总线不持久化（真相仍在会话日志）。

use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookEvent {
    ToolBefore { name: String },
    ToolAfter { name: String, output_len: usize },
    PermissionAsked { action: String, resource: String },
    Compacted { chars: usize },
    TitleGenerated { title: String },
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

#[derive(Default)]
pub struct HookBus {
    hooks: Vec<Box<dyn Hook>>,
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

    pub fn add(&mut self, hook: Box<dyn Hook>) {
        self.hooks.push(hook);
    }

    /// 触发事件，返回所有非空反馈，并记录到内存日志。
    pub fn fire(&self, event: &HookEvent) -> Vec<String> {
        let mut feedback = Vec::new();
        for hook in &self.hooks {
            if let Some(text) = hook.on_event(event) {
                feedback.push(text);
            }
        }
        self.log
            .lock()
            .unwrap()
            .push(format!("{event:?} => {} 条反馈", feedback.len()));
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
}
