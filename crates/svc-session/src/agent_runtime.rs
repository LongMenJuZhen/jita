//! agent 运行时：把 `jita-agent` 的定义、权限、工具、skills 接进 GDK 会话
//! （文档 15 阶段 D）。框架核心不依赖它；这里只做组装。

use jita_agent::definition::{AgentInfo, AgentRegistry};
use jita_agent::permission::{PermissionGate, PermissionRequest};
use jita_agent::tools::{Registry as ToolRegistry, SkillInfo, TodoItem, ToolContext, ToolDescriptor};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct AgentRuntime {
    pub registry: AgentRegistry,
    pub tools: ToolRegistry,
    pub agent_id: String,
    pub todos: Arc<Mutex<Vec<TodoItem>>>,
    pub skills: Arc<Vec<SkillInfo>>,
    pub permission_gate: Arc<Mutex<PermissionGate>>,
    pub pending: Arc<Mutex<Vec<PermissionRequest>>>,
    pub network: bool,
}

impl AgentRuntime {
    /// 加载内置 + 自定义 agent / skills；`agent_id` 覆盖默认 agent。
    pub fn new(project: &Path, agent_id: Option<&str>) -> Self {
        let mut registry = AgentRegistry::builtins();
        let mut roots = jita_agent::default_roots(project);
        if let Some(extra) = std::env::var_os("JITA_AGENT_ROOTS") {
            for dir in std::env::split_paths(&extra) {
                roots.push(dir);
            }
        }
        let _ = registry.load_default(project);
        let _ = registry.load_paths(&roots, None);
        let skills = jita_agent::skill::discover(&roots).unwrap_or_default();
        let id = agent_id
            .map(str::to_owned)
            .or_else(|| std::env::var("JITA_AGENT").ok())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| registry.default_id.clone());
        let agent = registry.resolve(Some(&id));
        let gate = PermissionGate::new(
            agent
                .map(|a| a.permissions.clone())
                .unwrap_or_else(jita_agent::default_rules),
        );
        Self {
            registry,
            tools: ToolRegistry::all(),
            agent_id: id,
            todos: Arc::new(Mutex::new(Vec::new())),
            skills: Arc::new(skills),
            permission_gate: Arc::new(Mutex::new(gate)),
            pending: Arc::new(Mutex::new(Vec::new())),
            network: std::env::var("JITA_OFFLINE").is_err(),
        }
    }

    pub fn agent(&self) -> Option<&AgentInfo> {
        self.registry.get(&self.agent_id)
    }

    /// 模型可见的工具定义（按 agent 权限过滤；额外保留 jita 的两个外部副作用工具）。
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        match self.agent() {
            Some(agent) => self.tools.allowed_descriptors(agent),
            None => self.tools.descriptors(),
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
            network: self.network,
            output_limit: 50_000,
        }
    }

    /// agent 的 system prompt（含 instructions 与工具清单）。
    pub fn system_prompt(&self, project: &Path) -> String {
        let agent = self
            .agent()
            .cloned()
            .unwrap_or_else(|| AgentInfo::default_for(&self.agent_id));
        jita_agent::prompt::system_prompt(&agent, project, &self.descriptors())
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
}
