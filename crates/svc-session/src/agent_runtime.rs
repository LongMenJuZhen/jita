//! agent 运行时：把 `jita-agent` 的定义、权限、工具、skills 接进 GDK 会话
//! （文档 15 阶段 D/F）。框架核心不依赖它；这里只做组装。

use jita_agent::config::{AgentConfig, FormatterSpec};
use jita_agent::definition::{AgentInfo, AgentRegistry};
use jita_agent::hooks::{Hook, HookBus, HookEvent};
use jita_agent::instruction::InstructionFile;
use jita_agent::permission::{PermissionGate, PermissionRequest};
use jita_agent::tools::{Registry as ToolRegistry, SkillInfo, TodoItem, ToolContext, ToolDescriptor};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 文档 15 阶段 F：hooks 运行时接线。默认只装 `DefaultHook`（普通工具
/// 不产生反馈 → 不写额外日志，M0–M5 的 final_seq 断言不受影响）；
/// `JITA_AGENT_HOOKS=1` 时再装 `VerboseHook`，把每次工具调用的前后事件
/// 变成模型可见、可写进会话日志的反馈。
struct VerboseHook;

impl Hook for VerboseHook {
    fn on_event(&self, event: &HookEvent) -> Option<String> {
        match event {
            HookEvent::ToolBefore { name } => Some(format!("[hook] tool.before {name}")),
            HookEvent::ToolAfter { name, output_len } => {
                Some(format!("[hook] tool.after {name} ({output_len} chars)"))
            }
            _ => None,
        }
    }
}

/// agent 级模型参数（frontmatter 的 model/variant/temperature/top_p/steps/
/// request_headers/request_body），由 `run_gdk` 覆盖 ProviderConfig。
#[derive(Clone, Debug, Default)]
pub struct ModelOverrides {
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub steps: Option<usize>,
    pub variant: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub body: BTreeMap<String, Value>,
}

pub struct AgentRuntime {
    pub registry: AgentRegistry,
    pub tools: ToolRegistry,
    pub agent_id: String,
    pub todos: Arc<Mutex<Vec<TodoItem>>>,
    pub skills: Arc<Vec<SkillInfo>>,
    pub permission_gate: Arc<Mutex<PermissionGate>>,
    pub pending: Arc<Mutex<Vec<PermissionRequest>>>,
    /// 文档 15 阶段 F：运行时 hooks 总线（fire 事件、反馈可注入上下文）
    pub hooks: Arc<HookBus>,
    /// 是否把 hooks 反馈写进会话日志（默认关，避免改变 M0–M5 的 seq）
    pub hooks_to_log: bool,
    pub network: bool,
    /// 文档 15 阶段 H：config.toml 解析结果与派生态
    pub config: AgentConfig,
    pub extra_instructions: Vec<InstructionFile>,
    pub formatter_specs: Arc<Vec<FormatterSpec>>,
    pub references: Arc<BTreeMap<String, PathBuf>>,
    /// 文档 15 阶段 I：运行时自动压缩设置（opt-in，默认关闭）
    pub compaction: jita_agent::session::CompactionSettings,
}

impl AgentRuntime {
    /// 加载内置 + 自定义 agent / skills；`agent_id` 覆盖默认 agent。
    pub fn new(project: &Path, agent_id: Option<&str>) -> Self {
        // 文档 15 阶段 H：config.toml（全局 → 项目）驱动内联 agents / 全局权限 /
        // default_agent / 额外 instructions / skills / formatter / references。
        let config = AgentConfig::load(project);
        let mut registry = AgentRegistry::builtins();
        let mut roots = jita_agent::default_roots(project);
        if let Some(extra) = std::env::var_os("JITA_AGENT_ROOTS") {
            for dir in std::env::split_paths(&extra) {
                roots.push(dir);
            }
        }
        let _ = registry.load_default(project);
        let _ = registry.load_paths(&roots, None);
        // 内联 agents：disabled 移除，其余覆盖同 id
        for a in config.inline_agents() {
            if a.disabled {
                registry.agents.remove(&a.id);
            } else {
                registry.agents.insert(a.id.clone(), a);
            }
        }
        if let Some(id) = &config.default_agent {
            if registry.get(id).is_some_and(|a| a.is_selectable()) {
                registry.default_id = id.clone();
            }
        }
        let mut skills = jita_agent::skill::discover(&roots).unwrap_or_default();
        skills.extend(config.extra_skills(project));
        skills.sort_by(|a, b| a.id.cmp(&b.id));
        let id = agent_id
            .map(str::to_owned)
            .or_else(|| std::env::var("JITA_AGENT").ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| registry.default_id.clone());
        let agent = registry.resolve(Some(&id));
        // 文档 15 阶段 G：合并用户在 GUI/CLI 里保存的「总是允许」规则，
        // 重启或新会话后依然生效（对齐 opencode permission/saved.ts）。
        let saved = jita_agent::permission::load_saved(&jita_agent::permission::saved_path());
        // 全局 config.permissions 放在 agent 规则之后（last-match wins → 全局强制生效）
        let mut rules = agent
            .map(|a| a.permissions.clone())
            .unwrap_or_else(jita_agent::default_rules);
        if let Some(global) = &config.permissions {
            rules.extend(global.clone());
        }
        let gate = PermissionGate::with_saved(rules, saved);
        let compaction = config.compaction_settings();
        let mut hooks = HookBus::with_defaults();
        // 文档 15 阶段 O：会话/权限生命周期事件（SessionIdle 等）也要有可见反馈。
        hooks.add(Box::new(jita_agent::hooks::LifecycleHook));
        let hooks_to_log = std::env::var("JITA_AGENT_HOOKS").is_ok();
        if hooks_to_log {
            hooks.add(Box::new(VerboseHook));
        }
        Self {
            registry,
            tools: ToolRegistry::all(),
            agent_id: id,
            todos: Arc::new(Mutex::new(Vec::new())),
            skills: Arc::new(skills),
            permission_gate: Arc::new(Mutex::new(gate)),
            pending: Arc::new(Mutex::new(Vec::new())),
            hooks: Arc::new(hooks),
            hooks_to_log,
            network: std::env::var("JITA_OFFLINE").is_err(),
            formatter_specs: Arc::new(config.formatter_specs()),
            references: Arc::new(config.reference_sources(project)),
            extra_instructions: config.instruction_files(project),
            compaction,
            config,
        }
    }

    pub fn agent(&self) -> Option<&AgentInfo> {
        self.registry.get(&self.agent_id)
    }

    /// 模型可见的工具定义（文档 15 阶段 L：只含 `direct()` 工具 + 按 agent 权限过滤）。
    /// 命名空间 / codemode 子工具（worktree_create、artifact_read…）不进主模型清单，
    /// 避免撑大小模型工具集（M0 的 0.8b 小模型回归防护，对齐 opencode
    /// `core/tool.ts` 的 `Policy.direct`）；它们由 codemode catalog 编排或按名调用。
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        match self.agent() {
            Some(agent) => self.tools.model_descriptors(agent),
            None => self.tools.model_descriptors_all(),
        }
    }

    pub fn tool_context(
        &self,
        workspace: PathBuf,
        session_id: &str,
        session_dir: PathBuf,
    ) -> ToolContext {
        ToolContext {
            workspace,
            session_id: session_id.to_owned(),
            agent: self.agent_id.clone(),
            session_dir,
            todos: self.todos.clone(),
            skills: self.skills.clone(),
            agents: Arc::new(self.registry.all().into_iter().cloned().collect()),
            formatters: self.formatter_specs.clone(),
            references: self.references.clone(),
            lsp_servers: Arc::new(self.config.lsp_servers()),
            allow_external: false,
            network: self.network,
            // 文档 15 阶段 M/S：config.tool_output 驱动截断阈值与行数上限
            output_limit: self.config.tool_output_max_chars().unwrap_or(50_000),
            output_line_limit: self.config.tool_output_max_lines(),
            worktree_dir: self.config.worktree_directory(),
            snapshots_enabled: self.config.snapshots_enabled(),
        }
    }

    /// agent 的 system prompt（含 instructions 与工具清单）。
    pub fn system_prompt(&self, project: &Path) -> String {
        let agent = self
            .agent()
            .cloned()
            .unwrap_or_else(|| AgentInfo::default_for(&self.agent_id));
        jita_agent::prompt::system_prompt_with_env(
            &agent,
            project,
            &self.descriptors(),
            &self.extra_instructions,
            self.config.username.as_deref(),
            self.config.timezone.as_deref(),
        )
    }

    /// 文档 15 阶段 F：把 agent frontmatter 的模型参数抽出来，供 provider 使用。
    pub fn model_overrides(&self) -> ModelOverrides {
        let Some(a) = self.agent() else {
            return ModelOverrides {
                model: self.config.model.clone(),
                ..Default::default()
            };
        };
        let mut body = a.request_body.clone();
        // 文档 15 阶段 K：agent 级 options（v1 `options` 与未知 frontmatter 字段）
        // 作为 provider 特定参数透传（对齐 opencode 的 StructWithRest）。
        for (k, v) in &a.options {
            body.insert(k.clone(), v.clone());
        }
        if let Some(v) = &a.variant {
            // variant 不是 OpenAI 标准字段，放进 request_params 由兼容厂商消费
            body.insert("variant".into(), Value::String(v.clone()));
        }
        ModelOverrides {
            model: a.model
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| self.config.model.clone()),
            temperature: a.temperature.map(|v| v as f32),
            top_p: a.top_p.map(|v| v as f32),
            steps: a.steps,
            variant: a.variant.clone(),
            headers: a.request_headers.clone(),
            body,
        }
    }

    /// 触发一次 hooks 事件，返回模型可见的反馈。
    pub fn fire_hook(&self, event: &HookEvent) -> Vec<String> {
        self.hooks.fire(event)
    }

    pub fn roots(project: &Path) -> Vec<PathBuf> {
        jita_agent::default_roots(project)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_gate_denies_writes_and_allows_reads() {
        let dir = std::env::temp_dir().join(format!("jita-agent-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rt = AgentRuntime::new(&dir, Some("plan"));
        assert_eq!(rt.agent_id, "plan");
        let gate = rt.permission_gate.lock().unwrap();
        assert_eq!(gate.effect("write", "*"), jita_agent::PermissionEffect::Deny);
        assert_eq!(gate.effect("edit", "*"), jita_agent::PermissionEffect::Deny);
        assert_eq!(gate.effect("shell", "ls"), jita_agent::PermissionEffect::Ask);
        assert_eq!(gate.effect("read", "a.rs"), jita_agent::PermissionEffect::Allow);
        // plan 的工具清单里没有写工具
        let names: Vec<String> = rt.descriptors().into_iter().map(|d| d.name).collect();
        assert!(!names.contains(&"write".to_owned()));
        assert!(names.contains(&"glob".to_owned()));
        // system prompt 含 instructions 段落与工具清单
        let prompt = rt.system_prompt(&dir);
        assert!(prompt.contains("Active agent: Plan"));
        assert!(prompt.contains("# Tools"));
        assert!(prompt.contains("read-only planning mode"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_gate_allows_the_default_workflow() {
        let dir = std::env::temp_dir().join(format!("jita-agent-rt-build-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rt = AgentRuntime::new(&dir, Some("build"));
        assert_eq!(rt.agent_id, "build");
        assert_eq!(
            rt.permission_gate.lock().unwrap().effect("write", "*"),
            jita_agent::PermissionEffect::Allow
        );
        assert!(rt.descriptors().iter().any(|d| d.name == "write_file"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hooks_bus_is_wired_and_model_overrides_come_from_frontmatter() {
        let dir = std::env::temp_dir().join(format!("jita-agent-rt-hooks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir.join(".jita/agent")).unwrap();
        std::fs::write(
            dir.join(".jita/agent/custom.md"),
            "---\ndescription: custom\nmodel: qwen3.5:0.8b\nvariant: thinking\n\
             temperature: 0.3\ntop_p: 0.9\nsteps: 9\n\
             request:\n  headers:\n    X-Jita-Agent: custom\n---\nBe terse\n",
        )
        .unwrap();
        let rt = AgentRuntime::new(&dir, Some("custom"));
        let ov = rt.model_overrides();
        assert_eq!(ov.model.as_deref(), Some("qwen3.5:0.8b"));
        assert_eq!(ov.variant.as_deref(), Some("thinking"));
        assert_eq!(ov.temperature, Some(0.3));
        assert_eq!(ov.top_p, Some(0.9));
        assert_eq!(ov.steps, Some(9));
        assert_eq!(ov.headers.get("X-Jita-Agent").map(String::as_str), Some("custom"));
        assert_eq!(ov.body.get("variant"), Some(&Value::String("thinking".into())));

        // 运行时 hooks 总线可 fire，事件进入内存审计日志
        let fb = rt.fire_hook(&HookEvent::PermissionAsked {
            action: "shell".into(),
            resource: "rm -rf /".into(),
        });
        assert_eq!(fb.len(), 1);
        assert!(fb[0].contains("权限询问"));
        assert_eq!(rt.hooks.event_log().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_hook_bus_covers_all_eight_domains() {
        use jita_agent::hooks::HookDomain;
        let dir = std::env::temp_dir().join(format!("jita-agent-rt-domains-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rt = AgentRuntime::new(&dir, Some("build"));
        // 每个域各触发一次代表性事件
        let events = vec![
            HookEvent::SessionCreated { session_id: "s1".into() },
            HookEvent::MessageUpdated { role: "user".into() },
            HookEvent::PermissionReplied {
                action: "write".into(),
                resource: "a.rs".into(),
                reply: "allow".into(),
            },
            HookEvent::ToolBefore { name: "read".into() },
            HookEvent::ShellEnv { command: "ls".into(), cwd: "/tmp".into() },
            HookEvent::FileEdited { path: "a.rs".into() },
            HookEvent::CommandExecuted { name: "ship".into() },
            HookEvent::ModelRequest { model: "qwen3.5".into() },
        ];
        for e in &events {
            rt.fire_hook(e);
        }
        let log = rt.hooks.event_log();
        assert_eq!(log.len(), 8, "每个域一次 fire：{log:?}");
        for d in HookDomain::all() {
            assert!(
                log.iter().any(|l| l.starts_with(&format!("{}.", d.as_str()))),
                "运行时事件日志应含 {} 域：{log:?}",
                d.as_str()
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
