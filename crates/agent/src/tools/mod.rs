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

pub mod actions;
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
    /// 文档 15 阶段 S：config.tool_output.max_lines 行数上限（None = 不按行截断）
    pub output_line_limit: Option<usize>,
    /// 文档 15 阶段 S：config.worktree.directory（None = 默认 .jita/worktrees）
    pub worktree_dir: Option<PathBuf>,
    /// 文档 15 阶段 S：config.snapshots 开关（供 snapshot_* 工具）
    pub snapshots_enabled: bool,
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
            output_line_limit: None,
            worktree_dir: None,
            snapshots_enabled: true,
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

    /// 文档 15 阶段 M：把被截断的完整工具输出落盘到会话目录 `tool-output/`
    /// （对齐 opencode `core/tool-output.ts` 的输出保留 + outputPath），返回可回读
    /// 的绝对路径。best-effort：写失败不影响工具结果（日志仍是唯一真相）。
    pub fn persist_tool_output(&self, full_output: &str) -> Option<String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = self.session_dir.join("tool-output");
        std::fs::create_dir_all(&dir).ok()?;
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let n = N.fetch_add(1, Ordering::SeqCst);
        let path = dir.join(format!("tool_{ts}_{n}.txt"));
        std::fs::write(&path, full_output).ok()?;
        Some(path.display().to_string())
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
    /// 是否直接暴露给主模型（对齐 opencode `core/tool.ts` 的 `Policy.direct`）。
    /// 命名空间 / codemode 子工具（worktree_create、artifact_read、
    /// list_mcp_resources…）返回 false：不进主模型的 tools 清单，但仍可通过
    /// codemode 编排、按名字调用（Registry::get/execute）与 CLI 全量查看。
    /// 这样小模型面对的核心工具集保持稳定，同时精确子工具不丢失。
    fn direct(&self) -> bool {
        true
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
        let mut tools: Vec<Arc<dyn Tool>> = vec![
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
        // 文档 15 阶段 L：opencode 精确子工具族（真实动作，见 actions.rs）。
        tools.extend(actions::tools());
        for t in tools {
            reg.tools.insert(t.name().to_owned(), t);
        }
        // 别名：jita 既有日志/验收使用 write_file；opencode 的 bash 对应 shell
        reg.alias("write_file", "write");
        reg.alias("todowrite", "todo");
        reg.alias("todoread", "todo-read");
        reg.alias("bash", "shell");
        reg.alias("subagent", "task");
        // 文档 15 阶段 L：opencode 精确工具名 → jita 规范名。
        reg.alias("experimental_image_generate", "image-generate");
        reg.alias("experimental_video_generate", "video-generate");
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

    /// 文档 15 阶段 L：给**主模型**的工具定义——只含 `direct()` 工具，
    /// 再按 agent 权限过滤（对齐 opencode `core/tool.ts` 的 `Policy.direct` +
    /// `snapshot(permissions)`）。命名空间/codemode 子工具（worktree_create、
    /// artifact_read…）不进这里，因此小模型面对的核心工具集保持稳定；
    /// 它们改由 codemode catalog 编排或按名字调用。
    pub fn model_descriptors(&self, agent: &AgentInfo) -> Vec<ToolDescriptor> {
        self.tools
            .iter()
            .filter(|(_, tool)| tool.direct())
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

    /// 无 agent（无法确定权限）时的主模型工具清单：只含 direct 工具。
    pub fn model_descriptors_all(&self) -> Vec<ToolDescriptor> {
        self.tools
            .iter()
            .filter(|(_, tool)| tool.direct())
            .map(|(name, tool)| ToolDescriptor {
                name: name.clone(),
                description: tool.description().to_owned(),
                schema: tool.parameters(),
            })
            .collect()
    }

    /// 命名空间 / codemode 子工具名（`direct()==false`），供 CLI 全量展示。
    pub fn namespaced_names(&self) -> Vec<String> {
        self.tools
            .iter()
            .filter(|(_, tool)| !tool.direct())
            .map(|(name, _)| name.clone())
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
        let full = result.output.clone();
        // 文档 15 阶段 S 第一批：config.tool_output.max_lines 按行截断。
        // 诚实边界：v2.3.0 `tool-output.ts::truncate` 是「一次取 min(行边界, 字节边界)」，
        // 这里是「先按行裁、再按字符裁」两遍近似；对齐一次取 min 留到阶段 S 完整收尾。
        let mut line_truncated = false;
        let mut line_count = 0usize;
        let mut base = full.clone();
        if let Some(max_lines) = ctx.output_line_limit {
            let lines: Vec<&str> = base.lines().collect();
            line_count = lines.len();
            if lines.len() > max_lines {
                base = lines[..max_lines].join("\n");
                line_truncated = true;
            }
        }
        let char_truncated = base.chars().count() > ctx.output_limit;
        if line_truncated || char_truncated {
            let truncated: String = base.chars().take(ctx.output_limit).collect();
            let mut note = format!("共 {} 字符", full.chars().count());
            if line_truncated {
                note = format!("共 {} 行 / {} 字符", line_count, full.chars().count());
            }
            // 文档 15 阶段 M：截断时把完整输出落盘并返回可回读路径（opencode
            // tool-output.ts 的 RETENTION / outputPath 语义）。
            let saved = ctx.persist_tool_output(&full);
            result.output = format!(
                "{truncated}\n…[输出已截断，{note}{}]",
                saved
                    .as_deref()
                    .map(|p| format!("，完整输出：{p}"))
                    .unwrap_or_default()
            );
            result.structured["truncated"] = json!(true);
            if line_truncated {
                result.structured["line_truncated"] = json!(true);
                result.structured["line_count"] = json!(line_count);
            }
            if let Some(p) = saved {
                result.structured["output_path"] = json!(p);
            }
        } else {
            // 按行截断但字符未超限时也要保证 output 采用按行结果。
            result.output = base;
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
    /// 文档 15 阶段 L：别名与被别名工具保持同一 direct 策略。
    fn direct(&self) -> bool {
        self.inner.direct()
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
    fn namespaced_subtools_hidden_from_model_but_in_full_registry() {
        let reg = Registry::all();
        let all = reg.names();
        // 精确名都在全量清单里（codemode catalog / CLI 可见、可按名字调用）
        for n in [
            "worktree_create",
            "worktree_list",
            "worktree_remove",
            "artifact_read",
            "automation_pause",
            "list_mcp_resources",
            "models",
        ] {
            assert!(all.contains(&n.to_owned()), "全量清单缺精确名 {n}");
        }
        assert!(reg
            .descriptors()
            .iter()
            .any(|d| d.name == "worktree_create"));
        // 主模型清单只含 direct 工具：不含命名空间子工具，但保留核心工具与别名
        let model = reg.model_descriptors_all();
        let mnames: Vec<String> = model.into_iter().map(|d| d.name).collect();
        assert!(!mnames.contains(&"worktree_create".to_owned()));
        assert!(mnames.contains(&"write_file".to_owned()));
        assert!(mnames.contains(&"read".to_owned()));
        assert!(mnames.len() < all.len());
        assert!(!reg.namespaced_names().is_empty());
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
        // 文档 15 阶段 M：截断时完整输出落盘、返回可回读路径
        let saved = result.structured["output_path"]
            .as_str()
            .expect("应有 output_path");
        assert!(saved.contains("tool-output"), "落盘路径：{saved}");
        let full = std::fs::read_to_string(saved).unwrap();
        assert!(full.chars().count() > 10, "落盘应为未截断的完整输出：{full:?}");
        assert!(result.output.contains("完整输出"), "提示应指向落盘文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

#[test]
    fn output_line_limit_truncates_by_lines_and_default_is_unchanged() {
        let dir = std::env::temp_dir().join(format!("jita-tool-lines-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("lines.txt"), "a\nb\nc\nd\ne\n").unwrap();
        let reg = Registry::all();

        // 默认（None）：按行上限关闭，字段默认关闭保证旧行为逐字节不变
        let clean = ToolContext::new(dir.clone());
        assert_eq!(clean.output_line_limit, None);
        assert_eq!(clean.worktree_dir, None);
        assert!(clean.snapshots_enabled);
        let base = reg
            .execute("read", &json!({"filePath": "lines.txt"}), &clean)
            .unwrap();
        assert_eq!(base.structured.get("line_truncated"), None);
        assert!(base.output.contains("    5| e"));

        // max_lines = 2：按行截断，完整输出仍落盘可回读
        let mut ctx = ToolContext::new(dir.clone());
        ctx.output_line_limit = Some(2);
        let result = reg
            .execute("read", &json!({"filePath": "lines.txt"}), &ctx)
            .unwrap();
        assert_eq!(result.structured["line_truncated"], true);
        assert_eq!(result.structured["line_count"], 5);
        assert!(result.output.contains("共 5 行"), "提示应含行数：{:?}", result.output);
        assert!(!result.output.contains("    5| e"), "第 5 行应被裁掉");
        let saved = result.structured["output_path"]
            .as_str()
            .expect("按行截断也应落盘完整输出");
        let full = std::fs::read_to_string(saved).unwrap();
        assert!(full.contains("    5| e"), "落盘应为完整输出：{full:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
