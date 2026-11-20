//! 工具系统（对齐 opencode `core/tool/*`）。
//!
//! - `Tool` trait + `Registry`：名称、描述、JSON schema、执行、输出截断
//! - 工具名与 opencode 对齐；`write_file` 作为 `write` 的别名保留（jita 既有会话日志依赖）
//! - 权限的动作名与工具名一致（`edit`/`read`/`shell`/`external_directory` 等）

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::definition::AgentInfo;
use crate::permission::{PermissionEffect, PermissionGate, evaluate, expand_home, external_directory};

pub mod codemode;
pub mod fs;
pub mod media;
pub mod meta;
pub mod shell;
pub mod web;

// ---------------------------------------------------------------- 数据结构

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
    pub priority: String,
}

/// skills 的最小表示（阶段 C 的 `skill` 模块复用）。
#[derive(Clone, Debug, PartialEq)]
pub struct SkillInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub content: String,
    pub path: PathBuf,
}

/// 工具执行上下文：工作区、会话、agent、共享的 todo/skill 状态。
pub struct ToolContext {
    pub workspace: PathBuf,
    pub session_id: String,
    pub agent: String,
    pub session_dir: PathBuf,
    pub todos: Arc<Mutex<Vec<TodoItem>>>,
    pub skills: Arc<Vec<SkillInfo>>,
    pub agents: Arc<Vec<AgentInfo>>,
    /// 文档 15 阶段 H：写后格式化器（config 驱动；空 = 不格式化）
    pub formatters: Arc<Vec<crate::config::FormatterSpec>>,
    /// 文档 15 阶段 H：命名外部上下文源（config.references）
    pub references: Arc<std::collections::BTreeMap<String, PathBuf>>,
    /// 文档 15 阶段 H：LSP server 配置（config.lsp）
    pub lsp_servers: Arc<Vec<crate::lsp::LspServer>>,
    /// 文档 15 阶段 K：是否已获 external_directory 权限（允许访问工作区外路径）
    pub allow_external: bool,
    /// 是否允许网络工具（离线时明确失败，不挂住）
    pub network: bool,
    /// 输出字符上限（opencode 也截断大输出）
    pub output_limit: usize,
}

impl ToolContext {
    pub fn new(workspace: PathBuf) -> Self {
        Self {
            session_dir: workspace.join(".jita").join("sessions"),
            workspace,
            session_id: "s1".into(),
            agent: "build".into(),
            todos: Arc::new(Mutex::new(Vec::new())),
            skills: Arc::new(Vec::new()),
            agents: Arc::new(crate::definition::builtins()),
            formatters: Arc::new(Vec::new()),
            references: Arc::new(std::collections::BTreeMap::new()),
            lsp_servers: Arc::new(Vec::new()),
            allow_external: false,
            network: true,
            output_limit: 50_000,
        }
    }

    pub fn with_agent(mut self, agent: &str) -> Self {
        self.agent = agent.to_owned();
        self
    }

    /// 文档 15 阶段 K：external_directory 已获批准时允许工作区外访问。
    pub fn with_external(mut self, allow: bool) -> Self {
        self.allow_external = allow;
        self
    }

    /// 工作区内的安全路径（对齐 opencode 的 external_directory 权限动作）：
    /// - 拒绝 `..` 逃逸；
    /// - 展开 `~` / `$HOME`（路径类动作）；
    /// - 绝对路径或展开后越出工作区时，除非已批准 `external_directory`，否则拒绝。
    /// 这样 `read /etc/passwd`、`edit ~/x` 默认不会静默读写工作区外文件。
    pub fn safe_path(&self, raw: &str) -> Result<PathBuf> {
        anyhow::ensure!(!raw.contains(".."), "路径不允许 .. : {raw}");
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let expanded = expand_home(raw, &home);
        let p = Path::new(&expanded);
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.workspace.join(p)
        };
        let outside = external_directory(raw, &self.workspace, &home).is_some();
        anyhow::ensure!(
            !outside || self.allow_external,
            "路径 {raw} 越出工作区 {}，需要 external_directory 权限\
             （可用 jita agent permission allow external_directory <dir> 批准）",
            self.workspace.display()
        );
        Ok(joined)
    }
}

#[derive(Clone, Debug)]
pub struct ToolResult {
    pub title: String,
    pub output: String,
    pub metadata: Value,
    pub structured: Value,
}

impl ToolResult {
    pub fn text(title: impl Into<String>, output: impl Into<String>) -> Self {
        let output = output.into();
        Self {
            title: title.into(),
            metadata: json!({}),
            structured: json!({ "output": output }),
            output,
        }
    }

    pub fn json(title: impl Into<String>, structured: Value, output: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            output: output.into(),
            metadata: json!({}),
            structured,
        }
    }
}

/// 供上层（GDK ToolProvider）生成模型可见的工具定义。
#[derive(Clone, Debug)]
pub struct ToolDescriptor {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    /// 权限动作名（默认与工具名相同；别名映射到规范动作）。
    fn action(&self) -> &'static str {
        self.name()
    }
    fn parameters(&self) -> Value;
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult>;
}

// ---------------------------------------------------------------- 注册表

pub struct Registry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::all()
    }
}

impl Registry {
    /// 注册 opencode 的全部工具（含 jita 兼容别名）。
    pub fn all() -> Self {
        let mut reg = Self {
            tools: BTreeMap::new(),
        };
        let tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(fs::ReadTool),
            Arc::new(fs::WriteTool),
            Arc::new(fs::EditTool),
            Arc::new(fs::PatchTool),
            Arc::new(fs::GlobTool),
            Arc::new(fs::GrepTool),
            Arc::new(fs::FileDiffTool),
            Arc::new(shell::ShellTool),
            Arc::new(web::WebFetchTool),
            Arc::new(web::WebSearchTool),
            Arc::new(meta::TodoWriteTool),
            Arc::new(meta::TodoReadTool),
            Arc::new(meta::QuestionTool),
            Arc::new(meta::TaskTool),
            Arc::new(meta::SkillTool),
            Arc::new(meta::SessionSearchTool),
            Arc::new(meta::ArtifactTool),
            Arc::new(meta::AutomationTool),
            Arc::new(meta::OpencodeTool),
            Arc::new(meta::McpResourceTool),
            Arc::new(meta::McpEventsTool),
            Arc::new(media::ImageGenerateTool),
            Arc::new(media::VideoGenerateTool),
            Arc::new(codemode::CodeModeTool),
            Arc::new(crate::lsp::LspDiagnosticsTool),
        ];
        for t in tools {
            reg.tools.insert(t.name().to_owned(), t);
        }
        // 别名：jita 既有日志/验收使用 write_file；opencode 的 bash 对应 shell
        reg.alias("write_file", "write");
        reg.alias("todowrite", "todo");
        reg.alias("todoread", "todo-read");
        reg.alias("bash", "shell");
        reg.alias("subagent", "task");
        reg
    }

    fn alias(&mut self, alias: &'static str, target: &str) {
        if let Some(t) = self.tools.get(target).cloned() {
            self.tools.insert(alias.to_owned(), Arc::new(AliasTool { alias, inner: t }));
        }
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.tools
            .iter()
            .map(|(name, tool)| ToolDescriptor {
                name: name.clone(),
                description: tool.description().to_owned(),
                schema: tool.parameters(),
            })
            .collect()
    }

    /// 按 agent 权限过滤出可执行的工具（deny 的工具不出现在给模型的列表里）。
    pub fn allowed_descriptors(&self, agent: &AgentInfo) -> Vec<ToolDescriptor> {
        self.tools
            .iter()
            .filter(|(_, tool)| {
                evaluate(tool.action(), "*", &agent.permissions).effect != PermissionEffect::Deny
            })
            .map(|(name, tool)| ToolDescriptor {
                name: name.clone(),
                description: tool.description().to_owned(),
                schema: tool.parameters(),
            })
            .collect()
    }

    pub fn evaluate(&self, name: &str, resource: &str, gate: &PermissionGate) -> PermissionEffect {
        let action = self
            .tools
            .get(name)
            .map(|t| t.action().to_owned())
            .unwrap_or_else(|| name.to_owned());
        gate.effect(&action, resource)
    }

    /// 执行工具（调用方负责先做权限检查与会话日志的意图/完成记录）。
    pub fn execute(
        &self,
        name: &str,
        args: &Value,
        ctx: &ToolContext,
    ) -> Result<ToolResult> {
        let tool = self
            .tools
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("未知工具：{name}"))?;
        let mut result = tool.execute(args, ctx)?;
        if result.output.chars().count() > ctx.output_limit {
            let truncated: String = result.output.chars().take(ctx.output_limit).collect();
            result.output = format!(
                "{truncated}\n…[输出已截断，共 {} 字符]",
                result.output.chars().count()
            );
            result.structured["truncated"] = json!(true);
        }
        Ok(result)
    }
}

struct AliasTool {
    alias: &'static str,
    inner: Arc<dyn Tool>,
}

impl Tool for AliasTool {
    fn name(&self) -> &'static str {
        self.alias
    }
    fn description(&self) -> &'static str {
        self.inner.description()
    }
    fn action(&self) -> &'static str {
        self.inner.action()
    }
    fn parameters(&self) -> Value {
        self.inner.parameters()
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        self.inner.execute(args, ctx)
    }
}

pub fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

pub fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("缺少参数 `{key}`"))
}

pub fn arg_opt_str<'a>(args: &'a Value, key: &str, default: &'a str) -> &'a str {
    args.get(key)
        .and_then(Value::as_str)
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_path_contains_workspace_escapes_and_honors_external_permission() {
        let dir = std::env::temp_dir().join(format!("jita-safepath-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolContext::new(dir.clone());
        // 工作区内相对路径放行
        assert!(ctx.safe_path("a.txt").is_ok());
        // .. 硬拒绝
        assert!(ctx.safe_path("../escape").is_err());
        // 工作区外绝对路径默认拒绝（external_directory 未批准）
        let outside = std::env::temp_dir().join("jita-safepath-outside.txt");
        let ext_err = ctx.safe_path(outside.to_str().unwrap());
        assert!(ext_err.is_err(), "越界路径应要求 external_directory 权限");
        assert!(ext_err.unwrap_err().to_string().contains("external_directory"));
        // 批准后放行
        let ctx2 = ToolContext::new(dir.clone()).with_external(true);
        assert!(ctx2.safe_path(outside.to_str().unwrap()).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_path_expands_home_only_when_external_permitted() {
        // ~ 展开后落在 home（工作区外），默认需 external_directory 权限。
        let dir = std::env::temp_dir().join(format!("jita-safepath-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolContext::new(dir.clone());
        if std::env::var_os("HOME").is_some() {
            assert!(ctx.safe_path("~/jita-test.txt").is_err(), "~/ 应在工作区外，需 external_directory 权限");
            let ctx2 = ToolContext::new(dir.clone()).with_external(true);
            assert!(ctx2.safe_path("~/jita-test.txt").is_ok());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registry_has_every_opencode_tool_and_jita_aliases() {
        let reg = Registry::all();
        let names = reg.names();
        for expected in [
            "read", "write", "edit", "patch", "glob", "grep", "shell", "webfetch",
            "websearch", "todo", "todo-read", "question", "task", "skill",
            "session-search", "file-diff", "artifact", "automation", "opencode",
            "mcp-resource", "mcp-events", "image-generate", "video-generate", "codemode",
            "write_file", "todowrite", "todoread", "bash", "subagent",
        ] {
            assert!(names.contains(&expected.to_owned()), "缺少工具 {expected}");
        }
        assert_eq!(reg.descriptors().len(), names.len());
        for d in reg.descriptors() {
            assert_eq!(d.schema["type"], "object", "{} 缺 schema", d.name);
        }
    }

    #[test]
    fn allowed_descriptors_hide_denied_tools() {
        let reg = Registry::all();
        let mut plan = crate::definition::builtins()
            .into_iter()
            .find(|a| a.id == "plan")
            .unwrap();
        plan.permissions.push(crate::permission::PermissionRule::new(
            "read", "*", PermissionEffect::Deny,
        ));
        let names: Vec<String> = reg
            .allowed_descriptors(&plan)
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert!(!names.contains(&"write".to_owned()));
        assert!(!names.contains(&"read".to_owned()));
        assert!(names.contains(&"glob".to_owned()));
    }

    #[test]
    fn output_is_truncated() {
        let dir = std::env::temp_dir().join(format!("jita-tool-trunc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut ctx = ToolContext::new(dir.clone());
        ctx.output_limit = 10;
        let reg = Registry::all();
        let result = reg
            .execute(
                "write",
                &json!({"path": "big.txt", "content": "0123456789abcdef"}),
                &ctx,
            )
            .unwrap();
        assert!(result.output.contains("输出已截断"));
        assert_eq!(result.structured["truncated"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
