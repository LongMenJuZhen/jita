//! codemode 工具（对齐 opencode `core/codemode/tool.ts`）。
//!
//! opencode 让模型写 TypeScript 调用工具；Rust 版不执行任意代码，
//! 而是让模型提交一个**调用计划**，由本工具在会话层按计划逐个真实执行。
//!
//! 文档 15 阶段 L：这是命名空间/codemode 子工具（`Policy.direct=false`，
//! 如 `worktree_create` / `list_mcp_resources`）的派发入口——
//! 它们不进主模型工具清单，但会出现在下面的全量 `contracts` 目录里，
//! 模型通过 codemode 编排它们，副作用真实生效。此前「上层会按计划逐个调用」
//! 只是注释、代码从未执行，阶段 L 把它补成真实执行（消除虚标）。

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::Path;

use super::{Registry, Tool, ToolContext, ToolResult, object};
use crate::permission::{Decision, PermissionGate};

pub struct CodeModeTool;

impl Tool for CodeModeTool {
    fn name(&self) -> &'static str {
        "codemode"
    }
    fn description(&self) -> &'static str {
        "列出全部可编排工具契约（含命名空间子工具）并按调用计划逐个真实执行"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "intent": {"type": "string"},
                "calls": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "tool": {"type": "string"},
                            "args": {"type": "object"}
                        },
                        "required": ["tool"]
                    }
                }
            }),
            &[],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let reg = Registry::all();
        // 全量契约目录：含 `direct=false` 的命名空间子工具（opencode
        // CodeMode catalog）。主模型工具清单用 model_descriptors（只 direct），
        // 两者分工即 `Policy.direct` 语义。
        let contracts: Vec<Value> = reg
            .descriptors()
            .into_iter()
            .map(|d| json!({ "tool": d.name, "description": d.description, "schema": d.schema }))
            .collect();
        let calls = args
            .get("calls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        // 当前 agent 的权限规则：与 GDK 直接调用同一套来源（agent 规则 +
        // config 全局权限 + 用户保存的 `always` 规则）。deny 不能借 codemode
        // 绕过；ask 也必须在执行前拦住。
        let mut rules = ctx
            .agents
            .iter()
            .find(|a| a.id == ctx.agent)
            .map(|a| a.permissions.clone())
            .unwrap_or_else(crate::permission::default_rules);
        if let Some(global) = crate::config::AgentConfig::load(&ctx.workspace).permissions {
            rules.extend(global);
        }
        let saved = crate::permission::load_saved(&crate::permission::saved_path());
        let gate = PermissionGate::with_saved(rules, saved);
        let unattended = PermissionGate::unattended_requested().then(Vec::new);
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();

        // 先整体校验计划：工具存在、不能嵌套 codemode、逐个做与直接调用
        // 完全相同的权限判断（含按路径资源与 external_directory）。
        // Ask / NeedsHuman 不执行，但只跳过该子调用；显式 deny 仍整体拒绝。
        let mut prepared = Vec::with_capacity(calls.len());
        for call in &calls {
            let name = call["tool"].as_str().unwrap_or_default();
            let tool = reg
                .get(name)
                .with_context(|| format!("codemode: 未知工具 `{name}`"))?;
            if name == "codemode" {
                bail!("codemode: 调用计划不能嵌套 codemode（避免递归）");
            }
            let cargs = call.get("args").cloned().unwrap_or_else(|| json!({}));
            let (action, resource) = permission_target(tool.as_ref(), &cargs, ctx, &home);
            let decision = gate.ask_with_unattended(
                &action,
                &[resource.clone()],
                &format!("允许 {action} {resource}？"),
                unattended.as_ref(),
            );
            match decision {
                Decision::Allow => prepared.push(PreparedCall {
                    allow_external: action == "external_directory",
                    needs_human: None,
                }),
                Decision::Deny => bail!(
                    "codemode: 工具 `{name}` 被 agent 权限拒绝（{action} {resource}）"
                ),
                Decision::Ask(req) | Decision::NeedsHuman(req) => prepared.push(PreparedCall {
                    allow_external: false,
                    needs_human: Some(json!({
                        "kind": "needs_human",
                        "action": req.action,
                        "resources": req.resources,
                        "message": req.message,
                        "agent": ctx.agent,
                    })),
                }),
            }
        }

        // 文档 15 阶段 L：按计划逐个真实执行，收集副作用结果。
        // 单个子调用失败不影响整体返回（错误如实记进 results），但调用计划
        // 整体作为 codemode 的 ToolResult 写进会话日志（意图/完成记录齐全）。
        let mut results = Vec::new();
        let mut executed = 0usize;
        let mut needs_human = 0usize;
        for (call, plan) in calls.iter().zip(prepared) {
            let name = call["tool"].as_str().unwrap_or_default();
            if let Some(error) = plan.needs_human {
                needs_human += 1;
                results.push(json!({
                    "tool": name,
                    "ok": false,
                    "error": error,
                }));
                continue;
            }
            let cargs = call.get("args").cloned().unwrap_or_else(|| json!({}));
            let subctx = context_with_external(ctx, plan.allow_external);
            executed += 1;
            match reg.execute(name, &cargs, &subctx) {
                Ok(r) => results.push(json!({
                    "tool": name,
                    "ok": true,
                    "output": r.output,
                    "structured": r.structured,
                })),
                Err(e) => results.push(json!({
                    "tool": name,
                    "ok": false,
                    "error": e.to_string(),
                })),
            }
        }

        Ok(ToolResult::json(
            "codemode",
            json!({
                "contracts": contracts,
                "calls": calls,
                "results": results,
                "count": contracts.len(),
                "executed": executed,
                "needs_human": needs_human,
                "note": "允许的子调用已真实执行；Ask/无人值守的调用未执行，返回结构化 needs_human",
            }),
            format!(
                "可编排工具 {} 个，调用计划 {} 步，已真实执行 {} 步，待人工批准 {} 步",
                contracts.len(),
                calls.len(),
                executed,
                needs_human
            ),
        ))
    }
}

struct PreparedCall {
    allow_external: bool,
    needs_human: Option<Value>,
}

/// 与 GDK 直接调用一致：`filePath` 优先，其次 `path`；越出工作区改用
/// `external_directory` 动作并取父目录作为资源。
fn permission_target(tool: &dyn Tool, args: &Value, ctx: &ToolContext, home: &Path) -> (String, String) {
    let mut action = tool.action().to_owned();
    let mut resource = args
        .get("filePath")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("*")
        .to_owned();
    if let Some(dir) = crate::permission::external_directory(&resource, &ctx.workspace, home) {
        action = "external_directory".to_owned();
        resource = dir;
    }
    (action, resource)
}

/// `ToolContext` 是共享引用；子调用若获批 external_directory，需要给它一个
/// 带 `allow_external` 的副本，避免越界路径被工具内 safe_path 二次拒绝。
fn context_with_external(ctx: &ToolContext, allow_external: bool) -> ToolContext {
    ToolContext {
        workspace: ctx.workspace.clone(),
        session_id: ctx.session_id.clone(),
        agent: ctx.agent.clone(),
        session_dir: ctx.session_dir.clone(),
        todos: ctx.todos.clone(),
        skills: ctx.skills.clone(),
        agents: ctx.agents.clone(),
        formatters: ctx.formatters.clone(),
        references: ctx.references.clone(),
        lsp_servers: ctx.lsp_servers.clone(),
        allow_external,
        network: ctx.network,
        output_limit: ctx.output_limit,
        output_line_limit: ctx.output_line_limit,
        worktree_dir: ctx.worktree_dir.clone(),
        snapshots_enabled: ctx.snapshots_enabled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ToolContext {
        let dir = std::env::temp_dir().join(format!(
            "jita-codemode-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        ToolContext::new(dir)
    }

    #[test]
    fn codemode_returns_contracts_and_validates_calls() {
        let ctx = ctx();
        let reg = Registry::all();
        let result = reg
            .execute(
                "codemode",
                &json!({"intent": "read then write", "calls": [{"tool": "read", "args": {"filePath": "a"}}]}),
                &ctx,
            )
            .unwrap();
        assert!(result.structured["count"].as_u64().unwrap() >= 24);
        assert_eq!(result.structured["calls"].as_array().unwrap().len(), 1);
        assert!(reg
            .execute(
                "codemode",
                &json!({"calls": [{"tool": "does_not_exist"}]}),
                &ctx,
            )
            .is_err());
        // 禁止嵌套 codemode
        assert!(reg
            .execute(
                "codemode",
                &json!({"calls": [{"tool": "codemode"}]}),
                &ctx,
            )
            .is_err());
        let _ = std::fs::remove_dir_all(&ctx.workspace);
    }

    /// 文档 15 阶段 L：codemode 真实执行命名空间子工具（worktree_create 建目录）。
    #[test]
    fn codemode_really_executes_namespaced_subtool_plan() {
        let ctx = ctx();
        let reg = Registry::all();
        // worktree_create 需要真实 git 仓库与一个 HEAD。
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&ctx.workspace)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&ctx.workspace)
            .args([
                "-c", "user.email=a@b", "-c", "user.name=a", "commit", "-q",
                "--allow-empty", "-m", "init",
            ])
            .status()
            .unwrap()
            .success());
        let result = reg
            .execute(
                "codemode",
                &json!({
                    "intent": "建一个 worktree",
                    "calls": [{
                        "tool": "worktree_create",
                        "args": {"name": "via-codemode"},
                    }],
                }),
                &ctx,
            )
            .unwrap();
        assert_eq!(result.structured["executed"], 1);
        assert_eq!(result.structured["results"][0]["ok"], true);
        assert!(ctx
            .workspace
            .join(".jita/worktrees/via-codemode")
            .exists());
        // 全量契约目录含命名空间子工具（主模型清单不含，见 mod.rs 测试）
        let contracts = result.structured["contracts"].as_array().unwrap();
        assert!(contracts.iter().any(|c| c["tool"] == "worktree_create"));
        let _ = std::fs::remove_dir_all(&ctx.workspace);
    }

    /// deny 的工具不能借 codemode 绕过闸门。
    #[test]
    fn codemode_respects_agent_deny_rules() {
        let mut ctx = ctx();
        let mut plan = crate::definition::builtins()
            .into_iter()
            .find(|a| a.id == "plan")
            .unwrap();
        plan.permissions.push(crate::permission::PermissionRule::new(
            "worktree_create", "*", crate::permission::PermissionEffect::Deny,
        ));
        ctx.agents = std::sync::Arc::new(vec![plan]);
        ctx.agent = "plan".into();
        assert!(Registry::all()
            .execute(
                "codemode",
                &json!({"calls": [{"tool": "worktree_create", "args": {"name":"x"}}]}),
                &ctx,
            )
            .is_err());
        let _ = std::fs::remove_dir_all(&ctx.workspace);
    }

    /// Ask 资源不能借 codemode 执行；允许的子调用仍照常执行。
    #[test]
    fn codemode_skips_ask_calls_and_reports_needs_human() {
        let mut ctx = ctx();
        std::fs::write(ctx.workspace.join("ok.txt"), "readable\n").unwrap();
        let mut build = crate::definition::builtins()
            .into_iter()
            .find(|a| a.id == "build")
            .unwrap();
        build.permissions.push(crate::permission::PermissionRule::new(
            "artifact_create",
            "*",
            crate::permission::PermissionEffect::Ask,
        ));
        ctx.agents = std::sync::Arc::new(vec![build]);
        ctx.agent = "build".into();

        let result = Registry::all()
            .execute(
                "codemode",
                &json!({
                    "calls": [
                        {"tool": "read", "args": {"filePath": "ok.txt"}},
                        {"tool": "artifact_create", "args": {"name": "ask.txt", "content": "no"}},
                    ],
                }),
                &ctx,
            )
            .unwrap();
        assert_eq!(result.structured["executed"], 1);
        assert_eq!(result.structured["needs_human"], 1);
        assert_eq!(result.structured["results"][0]["ok"], true);
        assert_eq!(result.structured["results"][1]["ok"], false);
        assert_eq!(
            result.structured["results"][1]["error"]["kind"],
            "needs_human"
        );
        assert!(
            !ctx.workspace.join(".jita/artifacts/ask.txt").exists(),
            "Ask 子调用绝不能真实执行"
        );
        let _ = std::fs::remove_dir_all(&ctx.workspace);
    }

    /// 越界路径按 external_directory 动作判定，Ask 时不执行。
    #[test]
    fn codemode_uses_external_directory_action_for_ask() {
        let ctx = ctx();
        let outside_root = std::sync::Arc::new(std::env::temp_dir().join(format!(
            "jita-codemode-outside-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        std::fs::create_dir_all(outside_root.as_ref()).unwrap();
        let outside = outside_root.join("secret.txt");
        let result = Registry::all()
            .execute(
                "codemode",
                &json!({
                    "calls": [{
                        "tool": "write",
                        "args": {"path": outside.to_str().unwrap(), "content": "should not write"},
                    }],
                }),
                &ctx,
            )
            .unwrap();
        assert_eq!(result.structured["executed"], 0);
        assert_eq!(result.structured["needs_human"], 1);
        assert_eq!(
            result.structured["results"][0]["error"]["action"],
            "external_directory"
        );
        assert!(!outside.exists(), "external_directory ask 时不得写入");
        let _ = std::fs::remove_dir_all(&ctx.workspace);
        let _ = std::fs::remove_dir_all(outside_root.as_ref());
    }
}
