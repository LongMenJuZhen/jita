//! 文档 15 阶段 L：opencode 工具族的**真实动作**与精确名对齐。
//!
//! 阶段 A–K 的 `opencode` / `artifact` / `automation` / `session-search` /
//! `mcp-resource` / `mcp-events` 只是「返回元信息 / 写单个文件 / 登记一条记录」。
//! 对照 opencode v2.3.0 源码（`packages/core/src/tool/plugin/{opencode,artifact,
//! automation,session-search,mcp-resource,mcp-events}.ts`），这些工具其实是带
//! 子命令的工具族。本模块把它们做成真实、可验证的本地副作用，并注册 opencode
//! 的精确工具名（`worktree_create` / `artifact_read` / `list_mcp_resources` …）。
//!
//! 全部纯本地：worktree 走 `git worktree`（无网络/凭据），artifact/automation 走
//! `<workspace>/.jita/` 文件 CRUD，mcp 复用现有 stdio 桥与配置。诚实边界：
//! automation 只做登记与状态管理（真实 cron/event 调度 + LLM 触发属需常驻进程的
//! 后续能力）；`models` 返回本地已知模型（在线 models.dev 目录需网络，离线明确标注）。

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{
    Tool, ToolContext, ToolResult, arg_opt_str, arg_str, meta, object,
};

/// 紧凑的子工具载体：名字 + 描述 + JSON schema + 权限动作 + 一个执行函数。
/// 比给每个子命令写一个 struct 简单，且保持 `Tool` trait 的全部能力。
pub struct FnTool {
    name: &'static str,
    description: &'static str,
    schema: Value,
    action: &'static str,
    run: fn(&Value, &ToolContext) -> Result<ToolResult>,
}

impl Tool for FnTool {
    fn name(&self) -> &'static str {
        self.name
    }
    fn description(&self) -> &'static str {
        self.description
    }
    fn action(&self) -> &'static str {
        self.action
    }
    /// 文档 15 阶段 L：这些是 opencode 命名空间/codemode 子工具（`Policy.direct=false`），
    /// 不直接暴露给主模型（否则 0.8b 小模型面对 49 个工具不再产生 tool_call）。
    /// 仍可通过 codemode catalog、按名字调用、CLI 全量清单访问。
    fn direct(&self) -> bool {
        false
    }
    fn parameters(&self) -> Value {
        self.schema.clone()
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        (self.run)(args, ctx)
    }
}

fn ok(name: &str, structured: Value, output: impl Into<String>) -> Result<ToolResult> {
    Ok(ToolResult::json(name, structured, output))
}

fn safe_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
    {
        bail!("非法名称：{name}");
    }
    Ok(())
}

fn git(workspace: &Path, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(args)
        .output()
        .with_context(|| format!("执行 git {} 失败", args.join(" ")))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "git {} 失败：{}{}",
            args.join(" "),
            stdout.trim(),
            stderr.trim()
        );
    }
    Ok(stdout)
}

/// 解析 `git worktree list --porcelain` 成结构化数组。
fn git_worktrees(workspace: &Path) -> Result<Vec<Value>> {
    let text = git(workspace, &["worktree", "list", "--porcelain"])?;
    let mut out: Vec<Value> = Vec::new();
    let mut cur: Option<serde_json::Map<String, Value>> = None;
    for line in text.lines() {
        if let Some(dir) = line.strip_prefix("worktree ") {
            if let Some(w) = cur.take() {
                out.push(Value::Object(w));
            }
            let mut m = serde_json::Map::new();
            m.insert("directory".into(), json!(dir));
            m.insert("head".into(), json!(""));
            m.insert("branch".into(), Value::Null);
            m.insert("detached".into(), json!(false));
            cur = Some(m);
        } else if let Some(w) = cur.as_mut() {
            if let Some(head) = line.strip_prefix("HEAD ") {
                w.insert("head".into(), json!(head));
            } else if let Some(branch) = line.strip_prefix("branch ") {
                w.insert("branch".into(), json!(branch));
            } else if line == "detached" {
                w.insert("detached".into(), json!(true));
            }
        }
    }
    if let Some(w) = cur.take() {
        out.push(Value::Object(w));
    }
    Ok(out)
}

// ---------------------------------------------------------------- worktree
// opencode `tool/plugin/opencode.ts:180/194/206` + `core/worktree.ts`。
// 目录固定落在 `<workspace>/.jita/worktrees/<name>`（工作区内，阶段 K 的
// external_directory 约束不触发），无需网络/凭据。

fn worktrees_dir(ctx: &ToolContext) -> PathBuf {
    // 文档 15 阶段 S：config.worktree.directory 覆盖默认 <workspace>/.jita/worktrees。
    ctx.worktree_dir
        .clone()
        .unwrap_or_else(|| ctx.workspace.join(".jita").join("worktrees"))
}

fn act_worktree_create(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let name = arg_str(args, "name")?;
    safe_name(name)?;
    let base = worktrees_dir(ctx);
    std::fs::create_dir_all(&base)?;
    let dir = base.join(name);
    if dir.exists() {
        bail!("worktree {name} 已存在：{}", dir.display());
    }
    let branch = format!("jita-{name}");
    let d = dir.to_string_lossy().to_string();
    git(
        &ctx.workspace,
        &["worktree", "add", "-b", &branch, &d],
    )?;
    ok(
        "worktree_create",
        json!({ "name": name, "directory": d, "branch": branch }),
        format!("已创建 worktree {name}（分支 {branch}）→ {d}"),
    )
}

fn act_worktree_list(_args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let worktrees = git_worktrees(&ctx.workspace)?;
    let listing = worktrees
        .iter()
        .map(|w| {
            format!(
                "{} [{}]",
                w["directory"].as_str().unwrap_or(""),
                w["branch"].as_str().unwrap_or("detached")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    ok(
        "worktree_list",
        json!({ "worktrees": worktrees, "count": worktrees.len() }),
        format!("共 {} 个 worktree：\n{listing}", worktrees.len()),
    )
}

fn act_worktree_remove(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let directory = arg_str(args, "directory")?;
    // 安全：只允许删除已注册的 worktree，拒绝删除任意路径。
    let listed = git_worktrees(&ctx.workspace)?;
    if !listed
        .iter()
        .any(|w| w["directory"].as_str() == Some(directory))
    {
        bail!("{directory} 不是已注册的 worktree（拒绝删除任意路径）");
    }
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let mut gargs = vec!["worktree", "remove", directory];
    if force {
        gargs.push("--force");
    }
    git(&ctx.workspace, &gargs)?;
    ok(
        "worktree_remove",
        json!({ "directory": directory, "removed": true }),
        format!("已移除 worktree {directory}"),
    )
}

// ---------------------------------------------------------------- artifact
// opencode `tool/plugin/artifact.ts:74/98/114/137`。目录沿用阶段 A–K 的
// `<workspace>/.jita/artifacts/`，新增 read/update/delete 真实 CRUD。

fn artifacts_dir(ctx: &ToolContext) -> Result<PathBuf> {
    let dir = ctx.workspace.join(".jita").join("artifacts");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn artifact_path(args: &Value, ctx: &ToolContext) -> Result<(String, PathBuf)> {
    let name = arg_str(args, "name")?.to_owned();
    safe_name(&name)?;
    Ok((name.clone(), artifacts_dir(ctx)?.join(name)))
}

fn act_artifact_create(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let (name, path) = artifact_path(args, ctx)?;
    let content = arg_str(args, "content")?;
    std::fs::write(&path, content)?;
    let p = path.display().to_string();
    ok(
        "artifact_create",
        json!({ "name": name, "path": p, "bytes": content.len() }),
        format!("已创建 artifact {name} → {p}"),
    )
}

fn act_artifact_read(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let (name, path) = artifact_path(args, ctx)?;
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("artifact {name} 不存在：{}", path.display()))?;
    ok(
        "artifact_read",
        json!({ "name": name, "content": content, "bytes": content.len() }),
        content,
    )
}

fn act_artifact_update(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let (name, path) = artifact_path(args, ctx)?;
    anyhow::ensure!(path.exists(), "artifact {name} 不存在，不能 update");
    let content = arg_str(args, "content")?;
    std::fs::write(&path, content)?;
    ok(
        "artifact_update",
        json!({ "name": name, "bytes": content.len(), "updated": true }),
        format!("已更新 artifact {name}"),
    )
}

fn act_artifact_delete(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let (name, path) = artifact_path(args, ctx)?;
    let existed = path.exists();
    if existed {
        std::fs::remove_file(&path)?;
    }
    ok(
        "artifact_delete",
        json!({ "name": name, "deleted": existed }),
        format!(
            "{} artifact {name}",
            if existed { "已删除" } else { "不存在，无需删除" }
        ),
    )
}

// ---------------------------------------------------------------- automation
// opencode `tool/plugin/automation.ts:90/102/119/132/146` 的 create/list/
// pause/resume/delete。状态落 `<workspace>/.jita/automations/<name>.json`。
// 诚实边界：这里做登记与 enabled 状态机；真实 cron/event 调度与 LLM 触发
// 需要常驻进程，属后续能力（文档标注）。

fn automations_dir(ctx: &ToolContext) -> Result<PathBuf> {
    let dir = ctx.workspace.join(".jita").join("automations");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn automation_path(args: &Value, ctx: &ToolContext) -> Result<(String, PathBuf)> {
    let name = arg_str(args, "name")?.to_owned();
    safe_name(&name)?;
    Ok((name.clone(), automations_dir(ctx)?.join(format!("{name}.json"))))
}

fn load_automation(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&text)?)
}

fn write_automation(path: &Path, v: &Value) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(v)?)?;
    Ok(())
}

fn act_automation_create(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let (name, path) = automation_path(args, ctx)?;
    anyhow::ensure!(!path.exists(), "automation {name} 已存在");
    let record = json!({
        "name": name,
        "schedule": arg_opt_str(args, "schedule", ""),
        "prompt": arg_opt_str(args, "prompt", ""),
        "enabled": true,
    });
    write_automation(&path, &record)?;
    ok(
        "automation_create",
        record,
        format!("已创建 automation {name}（enabled）"),
    )
}

fn act_automation_list(_args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let dir = automations_dir(ctx)?;
    let mut items = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                if let Ok(mut v) = load_automation(&p) {
                    // 兼容阶段 A–K 的 AutomationTool（无 enabled 字段）：默认 true。
                    if v.get("enabled").is_none() {
                        if let Some(m) = v.as_object_mut() {
                            m.insert("enabled".into(), json!(true));
                        }
                    }
                    items.push(v);
                }
            }
        }
    }
    items.sort_by(|a, b| {
        a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or(""))
    });
    ok(
        "automation_list",
        json!({ "automations": items, "count": items.len() }),
        format!("共 {} 个 automation", items.len()),
    )
}

fn set_enabled(args: &Value, ctx: &ToolContext, enabled: bool, verb: &str) -> Result<ToolResult> {
    let (name, path) = automation_path(args, ctx)?;
    let mut v = load_automation(&path)
        .with_context(|| format!("automation {name} 不存在：{}", path.display()))?;
    if let Some(m) = v.as_object_mut() {
        m.insert("enabled".into(), json!(enabled));
    }
    write_automation(&path, &v)?;
    ok(
        &format!("automation_{verb}"),
        json!({ "name": name, "enabled": enabled }),
        format!("已{verb} automation {name}"),
    )
}

fn act_automation_pause(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    set_enabled(args, ctx, false, "pause")
}

fn act_automation_resume(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    set_enabled(args, ctx, true, "resume")
}

fn act_automation_delete(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let (name, path) = automation_path(args, ctx)?;
    let existed = path.exists();
    if existed {
        std::fs::remove_file(&path)?;
    }
    ok(
        "automation_delete",
        json!({ "name": name, "deleted": existed }),
        format!(
            "{} automation {name}",
            if existed { "已删除" } else { "不存在，无需删除" }
        ),
    )
}

// ---------------------------------------------------------------- mcp 精确名
// opencode `tool/plugin/mcp-resource.ts:19/49`、`mcp-events.ts:35`。

fn act_list_mcp_resources(_args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    let servers = crate::mcp::load_config(&ctx.workspace);
    let mut resources = Vec::new();
    for s in &servers {
        for uri in s.resources.keys() {
            resources.push(json!({ "server": s.name, "uri": uri }));
        }
    }
    ok(
        "list_mcp_resources",
        json!({ "resources": resources, "count": resources.len() }),
        format!("共 {} 个 MCP 资源", resources.len()),
    )
}

fn act_read_mcp_resource(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    meta::McpResourceTool.execute(args, ctx)
}

fn act_list_mcp_events(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    meta::McpEventsTool.execute(args, ctx)
}

// ---------------------------------------------------------------- session read
// opencode `tool/plugin/session-search.ts:84` 的 read（单条记录）。

fn act_session_read(args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
    use jita_core::session_log::replay;
    let session = arg_str(args, "session")?;
    safe_name(session)?;
    let seq = args.get("seq").and_then(Value::as_u64);
    let path = ctx.session_dir.join(format!("{session}.hlog"));
    let rp = replay(&path).with_context(|| format!("会话不存在：{}", path.display()))?;
    let records: Vec<Value> = rp
        .records
        .iter()
        .filter(|r| seq.is_none_or(|s| r.seq == s))
        .map(|r| {
            json!({
                "seq": r.seq,
                "epoch": r.epoch,
                "kind": format!("{:?}", r.kind),
                "payload": r.payload,
            })
        })
        .collect();
    ok(
        "session_read",
        json!({ "session": session, "records": records, "count": records.len() }),
        format!("会话 {session} 读出 {} 条记录", records.len()),
    )
}

// ---------------------------------------------------------------- models
// opencode `tool/plugin/opencode.ts:236`（models 在在线侧查 models.dev）。
// 离线诚实降级：返回本地已知模型清单（env 配置 + 内置基线），可用 query 过滤。

fn act_models(args: &Value, _ctx: &ToolContext) -> Result<ToolResult> {
    let query = arg_opt_str(args, "query", "").to_lowercase();
    let mut models: Vec<Value> = Vec::new();
    if let Ok(m) = std::env::var("JITA_PROVIDER_MODEL") {
        if !m.is_empty() {
            models.push(json!({ "id": m, "source": "JITA_PROVIDER_MODEL" }));
        }
    }
    for id in [
        "qwen3.5:0.8b",
        "qwen3.5:2b",
        "qwen3.5:4b",
        "qwen3.5:9b",
    ] {
        models.push(json!({ "id": id, "source": "local-baseline" }));
    }
    if !query.is_empty() {
        models.retain(|m| m["id"].as_str().unwrap_or("").to_lowercase().contains(&query));
    }
    ok(
        "models",
        json!({
            "models": models,
            "count": models.len(),
            "offline": true,
            "note": "在线 models.dev 目录需网络；此处返回本地已知模型（env + 本地基线）",
        }),
        format!("匹配到 {} 个模型（离线本地清单）", models.len()),
    )
}

/// 注册 opencode 精确子工具名（阶段 L）。全部走真实动作。
pub fn tools() -> Vec<Arc<dyn Tool>> {
    let schema = |props: Value, req: &[&str]| object(props, req);
    let mk = |name, description, action, schema: Value, run| {
        Arc::new(FnTool {
            name,
            description,
            action,
            schema,
            run,
        }) as Arc<dyn Tool>
    };
    vec![
        mk(
            "worktree_create",
            "创建具名 git worktree（返回目录）；纯本地，无网络/凭据",
            "worktree_create",
            schema(
                json!({ "name": {"type": "string"} }),
                &["name"],
            ),
            act_worktree_create,
        ),
        mk(
            "worktree_list",
            "列出本仓库的全部 git worktree（--porcelain 解析）",
            "worktree_list",
            schema(json!({}), &[]),
            act_worktree_list,
        ),
        mk(
            "worktree_remove",
            "移除已注册的 git worktree（directory 必须是已注册项，拒绝任意路径）",
            "worktree_remove",
            schema(
                json!({ "directory": {"type": "string"}, "force": {"type": "boolean"} }),
                &["directory"],
            ),
            act_worktree_remove,
        ),
        mk(
            "artifact_create",
            "创建 artifact（写入 .jita/artifacts/<name>）",
            "artifact_create",
            schema(
                json!({ "name": {"type": "string"}, "content": {"type": "string"} }),
                &["name", "content"],
            ),
            act_artifact_create,
        ),
        mk(
            "artifact_read",
            "读取 artifact 内容",
            "artifact_read",
            schema(json!({ "name": {"type": "string"} }), &["name"]),
            act_artifact_read,
        ),
        mk(
            "artifact_update",
            "更新已存在的 artifact（覆盖写）",
            "artifact_update",
            schema(
                json!({ "name": {"type": "string"}, "content": {"type": "string"} }),
                &["name", "content"],
            ),
            act_artifact_update,
        ),
        mk(
            "artifact_delete",
            "删除 artifact",
            "artifact_delete",
            schema(json!({ "name": {"type": "string"} }), &["name"]),
            act_artifact_delete,
        ),
        mk(
            "automation_create",
            "创建 automation（登记 schedule/prompt，enabled）",
            "automation_create",
            schema(
                json!({
                    "name": {"type": "string"},
                    "schedule": {"type": "string"},
                    "prompt": {"type": "string"}
                }),
                &["name"],
            ),
            act_automation_create,
        ),
        mk(
            "automation_list",
            "列出全部 automation 及其 enabled 状态",
            "automation_list",
            schema(json!({}), &[]),
            act_automation_list,
        ),
        mk(
            "automation_pause",
            "暂停 automation（enabled=false）",
            "automation_pause",
            schema(json!({ "name": {"type": "string"} }), &["name"]),
            act_automation_pause,
        ),
        mk(
            "automation_resume",
            "恢复 automation（enabled=true）",
            "automation_resume",
            schema(json!({ "name": {"type": "string"} }), &["name"]),
            act_automation_resume,
        ),
        mk(
            "automation_delete",
            "删除 automation",
            "automation_delete",
            schema(json!({ "name": {"type": "string"} }), &["name"]),
            act_automation_delete,
        ),
        mk(
            "list_mcp_resources",
            "列出已配置 MCP server 暴露的资源",
            "list_mcp_resources",
            schema(json!({}), &[]),
            act_list_mcp_resources,
        ),
        mk(
            "read_mcp_resource",
            "读取 MCP server 的指定资源（server + uri）",
            "read_mcp_resource",
            schema(
                json!({ "server": {"type": "string"}, "uri": {"type": "string"} }),
                &["server", "uri"],
            ),
            act_read_mcp_resource,
        ),
        mk(
            "list_mcp_events",
            "列出最近的 MCP 事件（limit）",
            "list_mcp_events",
            schema(json!({ "limit": {"type": "integer"} }), &[]),
            act_list_mcp_events,
        ),
        mk(
            "session_read",
            "按会话名（+可选 seq）读出 hlog 记录",
            "session_read",
            schema(
                json!({ "session": {"type": "string"}, "seq": {"type": "integer"} }),
                &["session"],
            ),
            act_session_read,
        ),
        mk(
            "models",
            "搜索可用模型（离线：本地已知模型清单；在线 models.dev 需网络）",
            "models",
            schema(json!({ "query": {"type": "string"} }), &[]),
            act_models,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Registry;

    fn tmp() -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("jita-actions-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn reg_exec(name: &str, args: &Value, ctx: &ToolContext) -> ToolResult {
        Registry::all().execute(name, args, ctx).unwrap()
    }

    #[test]
    fn artifact_full_crud_is_real() {
        let dir = tmp();
        let ctx = ToolContext::new(dir.clone());
        let c = reg_exec(
            "artifact_create",
            &json!({ "name": "a.txt", "content": "hello" }),
            &ctx,
        );
        assert_eq!(c.structured["bytes"], 5);
        assert!(dir.join(".jita/artifacts/a.txt").exists());

        let r = reg_exec("artifact_read", &json!({ "name": "a.txt" }), &ctx);
        assert_eq!(r.structured["content"], "hello");

        reg_exec(
            "artifact_update",
            &json!({ "name": "a.txt", "content": "world!!" }),
            &ctx,
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(".jita/artifacts/a.txt")).unwrap(),
            "world!!"
        );

        let d = reg_exec("artifact_delete", &json!({ "name": "a.txt" }), &ctx);
        assert_eq!(d.structured["deleted"], true);
        assert!(!dir.join(".jita/artifacts/a.txt").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn artifact_name_rejects_traversal() {
        let dir = tmp();
        let ctx = ToolContext::new(dir.clone());
        assert!(Registry::all()
            .execute(
                "artifact_read",
                &json!({ "name": "../etc/passwd" }),
                &ctx,
            )
            .is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn automation_lifecycle_persists_enabled_state() {
        let dir = tmp();
        let ctx = ToolContext::new(dir.clone());
        reg_exec(
            "automation_create",
            &json!({ "name": "daily", "schedule": "0 9 * * *", "prompt": "sum" }),
            &ctx,
        );
        let l = reg_exec("automation_list", &json!({}), &ctx);
        assert_eq!(l.structured["count"], 1);
        assert_eq!(l.structured["automations"][0]["enabled"], true);

        reg_exec("automation_pause", &json!({ "name": "daily" }), &ctx);
        let l = reg_exec("automation_list", &json!({}), &ctx);
        assert_eq!(l.structured["automations"][0]["enabled"], false);

        reg_exec("automation_resume", &json!({ "name": "daily" }), &ctx);
        let l = reg_exec("automation_list", &json!({}), &ctx);
        assert_eq!(l.structured["automations"][0]["enabled"], true);

        let d = reg_exec("automation_delete", &json!({ "name": "daily" }), &ctx);
        assert_eq!(d.structured["deleted"], true);
        assert_eq!(
            reg_exec("automation_list", &json!({}), &ctx).structured["count"],
            0
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn worktree_create_list_remove_uses_real_git() {
        let dir = tmp();
        // 建一个真实 git 仓库（一个空 commit，worktree add 才有 HEAD）。
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args([
                "-c", "user.email=a@b", "-c", "user.name=a", "commit", "-q",
                "--allow-empty", "-m", "init",
            ])
            .status()
            .unwrap()
            .success());
        let ctx = ToolContext::new(dir.clone());

        let l0 = reg_exec("worktree_list", &json!({}), &ctx);
        assert_eq!(l0.structured["count"], 1); // 只有主工作树

        let c = reg_exec("worktree_create", &json!({ "name": "feat" }), &ctx);
        let created = c.structured["directory"].as_str().unwrap().to_owned();
        assert!(Path::new(&created).exists());

        let l1 = reg_exec("worktree_list", &json!({}), &ctx);
        assert_eq!(l1.structured["count"], 2);

        let rm = reg_exec("worktree_remove", &json!({ "directory": created }), &ctx);
        assert_eq!(rm.structured["removed"], true);
        assert_eq!(
            reg_exec("worktree_list", &json!({}), &ctx).structured["count"],
            1
        );

        // 安全：拒绝删除任意路径
        assert!(Registry::all()
            .execute(
                "worktree_remove",
                &json!({ "directory": "/etc" }),
                &ctx,
            )
            .is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn models_and_mcp_and_session_read_are_callable() {
        let dir = tmp();
        let ctx = ToolContext::new(dir.clone());
        let m = reg_exec("models", &json!({ "query": "qwen3.5" }), &ctx);
        assert!(m.structured["count"].as_u64().unwrap() >= 4);
        assert_eq!(m.structured["offline"], true);
        let r = reg_exec("list_mcp_resources", &json!({}), &ctx);
        assert_eq!(r.structured["count"], 0);
        let e = reg_exec("list_mcp_events", &json!({}), &ctx);
        assert_eq!(e.structured["count"], 0);
        // 无会话文件时明确报错，不静默成功
        assert!(Registry::all()
            .execute("session_read", &json!({ "session": "nope" }), &ctx)
            .is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
