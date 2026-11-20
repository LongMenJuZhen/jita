//! codemode 工具（对齐 opencode `core/codemode/tool.ts`）。
//!
//! opencode 让模型写 TypeScript 调用工具；Rust 版不执行任意代码，
//! 而是返回可调用的工具契约与调用计划（避免引入 JS 运行时），
//! 上层 jita-session 会按计划逐个调用工具并写会话日志。

use anyhow::Result;
use serde_json::{Value, json};

use super::{Registry, Tool, ToolContext, ToolResult, object};

pub struct CodeModeTool;

impl Tool for CodeModeTool {
    fn name(&self) -> &'static str {
        "codemode"
    }
    fn description(&self) -> &'static str {
        "列出可编排的工具契约并生成调用计划（不执行任意代码）"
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
    fn execute(&self, args: &Value, _ctx: &ToolContext) -> Result<ToolResult> {
        let reg = Registry::all();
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
        // 校验调用计划里的工具都存在
        for call in &calls {
            let name = call["tool"].as_str().unwrap_or_default();
            anyhow::ensure!(reg.get(name).is_some(), "codemode: 未知工具 `{name}`");
        }
        Ok(ToolResult::json(
            "codemode",
            json!({
                "contracts": contracts,
                "calls": calls,
                "count": contracts.len(),
                "note": "Rust 版不执行任意代码；调用计划由会话层逐个执行并写入日志",
            }),
            format!("可编排工具 {} 个，调用计划 {} 步", contracts.len(), calls.len()),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codemode_returns_contracts_and_validates_calls() {
        let dir = std::env::temp_dir().join(format!("jita-codemode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolContext::new(dir.clone());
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
        let _ = std::fs::remove_dir_all(&dir);
    }
}
