//! shell / bash 工具（对齐 opencode `tool/plugin/shell.ts`）。

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{Tool, ToolContext, ToolResult, arg_str, object};

pub struct ShellTool;

/// 正在运行的 shell 进程组。调用方（GDK）停止回合时阻塞线程收不到取消信号，
/// 需要从外面把这些进程组一起杀掉，否则 agent-run 退出后它们成为孤儿进程。
static RUNNING_GROUPS: Mutex<Option<HashSet<u32>>> = Mutex::new(None);

fn track_group(pid: u32, running: bool) {
    let mut guard = RUNNING_GROUPS.lock().unwrap_or_else(|e| e.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    if running {
        set.insert(pid);
    } else {
        set.remove(&pid);
    }
}

/// 杀掉本进程启动、仍在运行的全部 shell 进程组（停止回合 / 进程退出前调用）。
pub fn kill_running_groups() {
    let pids: Vec<u32> = {
        let mut guard = RUNNING_GROUPS.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_mut()
            .map(|set| set.drain().collect())
            .unwrap_or_default()
    };
    for pid in pids {
        kill_group(pid);
    }
}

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
        let timeout = args.get("timeout").and_then(Value::as_u64).unwrap_or(120);

        // 不再依赖系统 `timeout` 命令：Rust 侧计时，超时后杀整个进程组，
        // 这样系统没有 timeout 时也不会无限挂住（文档 00「可靠」）。
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(command)
            .current_dir(&workdir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // 独立进程组，超时可连同 sh 派生的子进程一起杀掉。
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("执行 shell 命令失败：{command}"))?;
        track_group(child.id(), true);
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout_thread = stdout.map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        });
        let stderr_thread = stderr.map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        });

        let started = Instant::now();
        let deadline = Duration::from_secs(timeout);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            let elapsed = started.elapsed();
            if elapsed >= deadline {
                kill_process_tree(&mut child);
                let _ = child.wait();
                break None;
            }
            let remaining = deadline.saturating_sub(elapsed);
            std::thread::sleep(remaining.min(Duration::from_millis(20)));
        };
        track_group(child.id(), false);

        let stdout = join_output(stdout_thread);
        let stderr = join_output(stderr_thread);
        if status.is_none() {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let hint = format!("工具不可用：shell 命令在 {elapsed_ms}ms 内未结束，已终止进程组");
            return Ok(ToolResult::json(
                "shell",
                json!({
                    "error": {
                        "kind": "timeout",
                        "tool": "shell",
                        "after_ms": elapsed_ms,
                        "hint": hint,
                        "stdout": stdout,
                        "stderr": stderr,
                    }
                }),
                format!("{hint}\n{stdout}{stderr}"),
            ));
        }

        let exit_code = status.and_then(|s| s.code()).unwrap_or(-1);
        let output = format!(
            "{stdout}{}{}",
            if stderr.is_empty() {
                ""
            } else {
                "\n[stderr]\n"
            },
            stderr
        );
        Ok(ToolResult::json(
            "shell",
            json!({
                "exit_code": exit_code,
                "stdout": stdout,
                "stderr": stderr,
            }),
            output,
        ))
    }
}

fn join_output(handle: Option<std::thread::JoinHandle<Vec<u8>>>) -> String {
    handle
        .and_then(|handle| handle.join().ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn kill_process_tree(child: &mut Child) {
    kill_group(child.id());
    let _ = child.kill();
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    // 进程组 id 在 process_group(0) 后等于子进程 pid；负号表示整个组。
    let _ = Command::new("kill")
        .arg("-KILL")
        .arg(format!("-{pid}"))
        .status();
}

#[cfg(not(unix))]
fn kill_group(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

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
    fn shell_timeout_kills_command_and_returns_structured_error() {
        let dir = std::env::temp_dir().join(format!(
            "jita-shell-timeout-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = ToolContext::new(dir.clone());
        let started = Instant::now();
        let result = super::super::Registry::all()
            .execute(
                "shell",
                &json!({"command": "sleep 3600", "timeout": 1}),
                &ctx,
            )
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "shell 超时没有在截止时间附近返回：{:?}",
            started.elapsed()
        );
        assert_eq!(result.structured["error"]["kind"], "timeout");
        assert_eq!(result.structured["error"]["tool"], "shell");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bash_alias_uses_shell_action() {
        let reg = super::super::Registry::all();
        assert_eq!(reg.get("bash").unwrap().action(), "shell");
    }
}
