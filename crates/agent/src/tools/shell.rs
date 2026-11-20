//! shell / bash 工具（对齐 opencode `tool/plugin/shell.ts`）。

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{Tool, ToolContext, ToolResult, arg_str, object};

pub struct ShellTool;

impl Tool for ShellTool {
    fn name(&self) -> &'static str {
        "shell"
    }
    fn description(&self) -> &'static str {
        "在工作区执行 shell 命令（外部副作用，需要权限）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "command": {"type": "string"},
                "workdir": {"type": "string"},
                "timeout": {"type": "integer"}
            }),
            &["command"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let command = arg_str(args, "command")?;
        let workdir = match args.get("workdir").and_then(Value::as_str) {
            Some(p) => ctx.safe_path(p)?,
            None => ctx.workspace.clone(),
        };
        let timeout = args
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .to_string();
        // 用系统 timeout 包一层，避免挂住 agent；没有 timeout 时直接 sh -c
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c");
        if std::process::Command::new("timeout")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            cmd.arg(format!("timeout {timeout} sh -c {}", shell_quote(command)));
        } else {
            cmd.arg(command);
        }
        let out = cmd
            .current_dir(&workdir)
            .output()
            .with_context(|| format!("执行 shell 命令失败：{command}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let output = format!(
            "{stdout}{}{}",
            if stderr.is_empty() { "" } else { "\n[stderr]\n" },
            stderr
        );
        Ok(ToolResult::json(
            "shell",
            json!({
                "exit_code": out.status.code().unwrap_or(-1),
                "stdout": stdout,
                "stderr": stderr,
            }),
            output,
        ))
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_runs_in_workspace_and_captures_output() {
        let dir = std::env::temp_dir().join(format!("jita-shell-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolContext::new(dir.clone());
        let result = super::super::Registry::all()
            .execute("shell", &json!({"command": "pwd && echo hi"}), &ctx)
            .unwrap();
        assert!(result.output.contains("hi"));
        assert_eq!(result.structured["exit_code"], 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bash_alias_uses_shell_action() {
        let reg = super::super::Registry::all();
        assert_eq!(reg.get("bash").unwrap().action(), "shell");
    }
}
