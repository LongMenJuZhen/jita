//! 会话/规划类工具：todo、question、task、skill、session-search、artifact、
//! automation、opencode、mcp-resource、mcp-events
//! （对齐 opencode `tool/plugin/{todo,question,subagent,skill,session-search,artifact,automation,opencode,mcp-*}*`）。

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{
    Registry, SkillInfo, TodoItem, TodoStatus, Tool, ToolContext, ToolResult, arg_str, object,
};

fn parse_status(s: &str) -> TodoStatus {
    match s {
        "in_progress" => TodoStatus::InProgress,
        "completed" => TodoStatus::Completed,
        "cancelled" => TodoStatus::Cancelled,
        _ => TodoStatus::Pending,
    }
}

// ---------------------------------------------------------------- todo

pub struct TodoWriteTool;

impl Tool for TodoWriteTool {
    fn name(&self) -> &'static str {
        "todo"
    }
    fn description(&self) -> &'static str {
        "写入/更新会话待办列表（pending / in_progress / completed / cancelled）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "todos": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {"type": "string"},
                            "status": {"type": "string"},
                            "priority": {"type": "string"}
                        },
                        "required": ["content", "status"]
                    }
                }
            }),
            &["todos"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let list = args
            .get("todos")
            .and_then(Value::as_array)
            .context("todo: 缺少 todos 数组")?;
        let items: Vec<TodoItem> = list
            .iter()
            .map(|v| TodoItem {
                content: v["content"].as_str().unwrap_or_default().to_owned(),
                status: parse_status(v["status"].as_str().unwrap_or("pending")),
                priority: v["priority"].as_str().unwrap_or("medium").to_owned(),
            })
            .collect();
        let count = items.len();
        *ctx.todos.lock().unwrap() = items.clone();
        Ok(ToolResult::json(
            "todo",
            json!({ "todos": items, "count": count }),
            format!("待办列表已更新，共 {count} 项"),
        ))
    }
}

pub struct TodoReadTool;

impl Tool for TodoReadTool {
    fn name(&self) -> &'static str {
        "todo-read"
    }
    fn description(&self) -> &'static str {
        "读取当前会话待办列表"
    }
    fn parameters(&self) -> Value {
        object(json!({}), &[])
    }
    fn execute(&self, _args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let items = ctx.todos.lock().unwrap().clone();
        Ok(ToolResult::json(
            "todo-read",
            json!({ "todos": items, "count": items.len() }),
            if items.is_empty() {
                "（待办列表为空）".into()
            } else {
                items
                    .iter()
                    .map(|t| format!("[{:?}] {}", t.status, t.content))
                    .collect::<Vec<_>>()
                    .join("\n")
            },
        ))
    }
}

// ---------------------------------------------------------------- question

pub struct QuestionTool;

impl Tool for QuestionTool {
    fn name(&self) -> &'static str {
        "question"
    }
    fn description(&self) -> &'static str {
        "向用户提问并等待选择（结果以结构化形式返回）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "questions": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {"type": "string"},
                            "header": {"type": "string"},
                            "options": {"type": "array"},
                            "multiple": {"type": "boolean"}
                        },
                        "required": ["question"]
                    }
                }
            }),
            &["questions"],
        )
    }
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let questions = args
            .get("questions")
            .and_then(Value::as_array)
            .context("question: 缺少 questions")?;
        anyhow::ensure!(!questions.is_empty(), "question: 至少要有一个问题");
        Ok(ToolResult::json(
            "question",
            json!({ "needs_user": true, "questions": questions }),
            format!("需要用户回答 {} 个问题", questions.len()),
        ))
    }
}

// ---------------------------------------------------------------- task / subagent

pub struct TaskTool;

impl Tool for TaskTool {
    fn name(&self) -> &'static str {
        "task"
    }
    fn description(&self) -> &'static str {
        "派生子 agent 执行独立任务（subagent_type 指定 agent）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "description": {"type": "string"},
                "prompt": {"type": "string"},
                "subagent_type": {"type": "string"},
                "session_id": {"type": "string"}
            }),
            &["description", "prompt"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let kind = args
            .get("subagent_type")
            .and_then(Value::as_str)
            .unwrap_or("general");
        let agent = ctx
            .agents
            .iter()
            .find(|a| a.id == kind)
            .with_context(|| format!("task: 未知子 agent `{kind}`"))?;
        anyhow::ensure!(
            agent.mode == crate::definition::AgentMode::Subagent
                || agent.mode == crate::definition::AgentMode::All,
            "task: `{}` 不是子 agent",
            agent.id
        );
        let description = arg_str(args, "description")?;
        let prompt = arg_str(args, "prompt")?;
        // 真实登记：阶段 D 由 svc-session 起子会话循环，这里产出可持久化的任务记录
        let record = json!({
            "subagent": agent.id,
            "description": description,
            "prompt": prompt,
            "parent_session": ctx.session_id,
            "status": "registered",
        });
        // 文档 15 阶段 G：登记到会话目录的 subtasks.jsonl，
        // `jita agent subtask list|run` 据此真正起子会话（复用 run_gdk）。
        let path = ctx.session_dir.join("subtasks.jsonl");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            use std::io::Write;
            let _ = writeln!(f, "{record}");
        }
        Ok(ToolResult::json(
            format!("task {}", agent.id),
            record,
            format!("已登记子任务（{kind}）：{description}"),
        ))
    }
}

// ---------------------------------------------------------------- skill

pub struct SkillTool;

impl Tool for SkillTool {
    fn name(&self) -> &'static str {
        "skill"
    }
    fn description(&self) -> &'static str {
        "加载 skill 内容注入上下文（skill:// URI）"
    }
    fn parameters(&self) -> Value {
        object(json!({ "name": {"type": "string"} }), &["name"])
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let name = arg_str(args, "name")?;
        let skill: &SkillInfo = ctx
            .skills
            .iter()
            .find(|s| s.id == name || s.name == name)
            .with_context(|| format!("skill: 未找到 `{name}`"))?;
        let output = format!(
            "<skill_content name=\"{}\">\n# Skill: {}\n\n{}\n\nBase directory: {}\n</skill_content>",
            skill.name,
            skill.name,
            skill.content.trim(),
            skill.path.display()
        );
        Ok(ToolResult::json(
            format!("skill {}", skill.name),
            json!({ "name": skill.name, "content": skill.content }),
            output,
        ))
    }
}

// ---------------------------------------------------------------- session-search

pub struct SessionSearchTool;

impl Tool for SessionSearchTool {
    fn name(&self) -> &'static str {
        "session-search"
    }
    fn description(&self) -> &'static str {
        "在本机会话日志里搜索关键词"
    }
    fn parameters(&self) -> Value {
        object(json!({ "query": {"type": "string"} }), &["query"])
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let query = arg_str(args, "query")?;
        let mut hits = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&ctx.session_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("hlog") {
                    continue;
                }
                if let Ok(rp) = jita_core::session_log::replay(&path) {
                    for r in &rp.records {
                        let text = r.payload.to_string();
                        if text.contains(query) {
                            hits.push(json!({
                                "session": path.file_stem().unwrap_or_default().to_string_lossy(),
                                "seq": r.seq,
                                "kind": format!("{:?}", r.kind),
                                "text": text.chars().take(200).collect::<String>(),
                            }));
                        }
                    }
                }
            }
        }
        Ok(ToolResult::json(
            "session-search",
            json!({ "query": query, "matches": hits, "count": hits.len() }),
            if hits.is_empty() {
                "没有匹配的历史记录".into()
            } else {
                format!("找到 {} 条历史记录", hits.len())
            },
        ))
    }
}

// ---------------------------------------------------------------- artifact / automation

fn write_under(ctx: &ToolContext, subdir: &str, name: &str, content: &str) -> Result<String> {
    anyhow::ensure!(!name.contains("..") && !name.contains('/'), "名称非法：{name}");
    let dir = ctx.workspace.join(".jita").join(subdir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    std::fs::write(&path, content)?;
    Ok(path.display().to_string())
}

pub struct ArtifactTool;

impl Tool for ArtifactTool {
    fn name(&self) -> &'static str {
        "artifact"
    }
    fn description(&self) -> &'static str {
        "把生成物写入工作区 .jita/artifacts/"
    }
    fn parameters(&self) -> Value {
        object(
            json!({ "name": {"type": "string"}, "content": {"type": "string"} }),
            &["name", "content"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let name = arg_str(args, "name")?;
        let content = arg_str(args, "content")?;
        let path = write_under(ctx, "artifacts", name, content)?;
        Ok(ToolResult::json("artifact", json!({ "path": path }), format!("已写入 {path}")))
    }
}

pub struct AutomationTool;

impl Tool for AutomationTool {
    fn name(&self) -> &'static str {
        "automation"
    }
    fn description(&self) -> &'static str {
        "登记定时自动化任务（name / schedule / prompt）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "name": {"type": "string"},
                "schedule": {"type": "string"},
                "prompt": {"type": "string"}
            }),
            &["name", "schedule", "prompt"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let name = arg_str(args, "name")?;
        let record = json!({
            "name": name,
            "schedule": arg_str(args, "schedule")?,
            "prompt": arg_str(args, "prompt")?,
        });
        let path = write_under(ctx, "automations", &format!("{name}.json"), &record.to_string())?;
        Ok(ToolResult::json("automation", record, format!("已登记自动化 {path}")))
    }
}

// ---------------------------------------------------------------- opencode / mcp

pub struct OpencodeTool;

impl Tool for OpencodeTool {
    fn name(&self) -> &'static str {
        "opencode"
    }
    fn description(&self) -> &'static str {
        "列出当前可用工具与 agent（元信息）"
    }
    fn parameters(&self) -> Value {
        object(json!({ "action": {"type": "string"} }), &[])
    }
    fn execute(&self, _args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let tools = Registry::all().names();
        let agents: Vec<String> = ctx.agents.iter().map(|a| a.id.clone()).collect();
        Ok(ToolResult::json(
            "opencode",
            json!({ "tools": tools, "agents": agents }),
            format!("可用工具 {} 个，agent {} 个", tools.len(), agents.len()),
        ))
    }
}

pub struct McpResourceTool;

impl Tool for McpResourceTool {
    fn name(&self) -> &'static str {
        "mcp-resource"
    }
    fn description(&self) -> &'static str {
        "读取 MCP server 暴露的资源（配置见 ~/.config/jita/mcp.json）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({ "server": {"type": "string"}, "uri": {"type": "string"} }),
            &["server", "uri"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let server = arg_str(args, "server")?;
        let uri = arg_str(args, "uri")?;
        let config = crate::mcp::load_config(&ctx.workspace);
        let entry = config
            .iter()
            .find(|s| s.name == server)
            .with_context(|| format!("mcp-resource: 未配置 server `{server}`"))?;
        let content = entry
            .resources
            .get(uri)
            .cloned()
            .unwrap_or_else(|| format!("（server {server} 未声明资源 {uri}）"));
        Ok(ToolResult::json(
            "mcp-resource",
            json!({ "server": server, "uri": uri, "content": content }),
            content,
        ))
    }
}

pub struct McpEventsTool;

impl Tool for McpEventsTool {
    fn name(&self) -> &'static str {
        "mcp-events"
    }
    fn description(&self) -> &'static str {
        "列出最近的 MCP 事件"
    }
    fn parameters(&self) -> Value {
        object(json!({ "limit": {"type": "integer"} }), &[])
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20) as usize;
        let path = ctx.workspace.join(".jita").join("mcp-events.log");
        let events: Vec<String> = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .rev()
            .take(limit)
            .map(str::to_owned)
            .collect();
        Ok(ToolResult::json(
            "mcp-events",
            json!({ "events": events, "count": events.len() }),
            if events.is_empty() {
                "（没有 MCP 事件）".into()
            } else {
                events.join("\n")
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ToolContext {
        // 每个测试用独立目录：并行时共享固定目录会被别的测试的 remove_dir_all 删掉，
        // 导致 task 工具写 subtasks.jsonl 时 NotFound（阶段 G 暴露的既有竞态）。
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "jita-meta-{}-{}-{}",
            std::process::id(),
            n,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        ToolContext::new(dir)
    }

    #[test]
    fn todo_write_and_read() {
        let ctx = ctx();
        let reg = Registry::all();
        reg.execute(
            "todo",
            &json!({"todos": [
                {"content": "实现 A", "status": "in_progress", "priority": "high"},
                {"content": "实现 B", "status": "pending"}
            ]}),
            &ctx,
        )
        .unwrap();
        let read = reg.execute("todo-read", &json!({}), &ctx).unwrap();
        assert_eq!(read.structured["count"], 2);
        assert!(read.output.contains("实现 A"));
    }

    #[test]
    fn question_needs_user_and_task_finds_subagent() {
        let ctx = ctx();
        let reg = Registry::all();
        let q = reg
            .execute(
                "question",
                &json!({"questions": [{"question": "用哪个模型？", "options": ["a", "b"]}]}),
                &ctx,
            )
            .unwrap();
        assert_eq!(q.structured["needs_user"], true);
        let t = reg
            .execute(
                "task",
                &json!({"description": "搜索代码", "prompt": "找 foo", "subagent_type": "explore"}),
                &ctx,
            )
            .unwrap();
        assert_eq!(t.structured["subagent"], "explore");
        assert_eq!(t.structured["status"], "registered");
        // 阶段 G：子任务登记到会话目录，供 CLI 真正启动子会话
        let queue = std::fs::read_to_string(ctx.session_dir.join("subtasks.jsonl")).unwrap();
        assert!(
            queue.contains(r#""subagent":"explore""#),
            "登记文件：{queue}"
        );
        assert!(reg
            .execute(
                "task",
                &json!({"description": "x", "prompt": "y", "subagent_type": "build"}),
                &ctx,
            )
            .is_err());
    }

    #[test]
    fn skill_artifact_automation_and_opencode() {
        let mut ctx = ctx();
        ctx.skills = std::sync::Arc::new(vec![SkillInfo {
            id: "review".into(),
            name: "Review".into(),
            description: "code review".into(),
            content: "Check the diff".into(),
            path: ctx.workspace.clone(),
        }]);
        let reg = Registry::all();
        let s = reg.execute("skill", &json!({"name": "review"}), &ctx).unwrap();
        assert!(s.output.contains("skill_content"));
        assert!(s.output.contains("Check the diff"));

        let a = reg
            .execute("artifact", &json!({"name": "out.txt", "content": "hi"}), &ctx)
            .unwrap();
        assert!(a.output.contains("out.txt"));
        let auto = reg
            .execute(
                "automation",
                &json!({"name": "daily", "schedule": "0 9 * * *", "prompt": "summarize"}),
                &ctx,
            )
            .unwrap();
        assert_eq!(auto.structured["name"], "daily");
        assert!(ctx.workspace.join(".jita/automations/daily.json").exists());

        let meta = reg.execute("opencode", &json!({}), &ctx).unwrap();
        assert!(meta.structured["tools"].as_array().unwrap().len() >= 24);
        assert!(meta.structured["agents"].as_array().unwrap().contains(&json!("build")));
    }

    #[test]
    fn mcp_resource_without_config_fails_clearly() {
        let ctx = ctx();
        let err = Registry::all()
            .execute("mcp-resource", &json!({"server": "nope", "uri": "x"}), &ctx)
            .unwrap_err();
        assert!(err.to_string().contains("未配置"));
    }
}
