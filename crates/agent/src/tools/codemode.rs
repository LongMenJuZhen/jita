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

use super::{Registry, Tool, ToolContext, ToolResult, object};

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

        // 当前 agent 的权限规则：被 deny 的工具不允许借 codemode 绕过闸门。
        let rules = ctx
            .agents
            .iter()
            .find(|a| a.id == ctx.agent)
            .map(|a| a.permissions.clone())
            .unwrap_or_else(crate::permission::default_rules);

        // 先整体校验计划：工具存在、不能嵌套 codemode、未被权限拒绝。
        for call in &calls {
            let name = call["tool"].as_str().unwrap_or_default();
            let tool = reg
                .get(name)
                .with_context(|| format!("codemode: 未知工具 `{name}`"))?;
            if name == "codemode" {
                bail!("codemode: 调用计划不能嵌套 codemode（避免递归）");
            }
            let eff = crate::permission::evaluate(tool.action(), "*", &rules).effect;
            if eff == crate::permission::PermissionEffect::Deny {
                bail!("codemode: 工具 `{name}` 被 agent 权限拒绝");
            }
        }

        // 文档 15 阶段 L：按计划逐个真实执行，收集副作用结果。
        // 单个子调用失败不影响整体返回（错误如实记进 results），但调用计划
        // 整体作为 codemode 的 ToolResult 写进会话日志（意图/完成记录齐全）。
        let mut results = Vec::new();
        for call in &calls {
            let name = call["tool"].as_str().unwrap_or_default();
            let cargs = call.get("args").cloned().unwrap_or_else(|| json!({}));
            match reg.execute(name, &cargs, ctx) {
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
                "executed": results.len(),
                "note": "调用计划已在会话层逐个真实执行；副作用生效，结果随 codemode 完成记录写入日志",
            }),
            format!(
                "可编排工具 {} 个，调用计划 {} 步，已真实执行 {} 步",
                contracts.len(),
                calls.len(),
                results.len()
            ),
        ))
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
}
