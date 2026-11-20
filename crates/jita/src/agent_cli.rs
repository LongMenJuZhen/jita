//! `jita agent list|show|tools|run`（文档 15 阶段 D）。
//! 与 GUI 的「多机」页一样复用 `jita-agent` 的注册表；不自己造状态。

use anyhow::{Context, Result};
use serde_json::json;
use std::path::Path;

use crate::cli::{AgentCommand, DevCommand};
use jita_agent::definition::{AgentInfo, AgentRegistry};
use jita_agent::tools::Registry as ToolRegistry;

fn load(project: &Path) -> AgentRegistry {
    let mut reg = AgentRegistry::builtins();
    let _ = reg.load_default(project);
    if let Some(extra) = std::env::var_os("JITA_AGENT_ROOTS") {
        let mut roots = jita_agent::default_roots(project);
        for dir in std::env::split_paths(&extra) {
            roots.push(dir);
        }
        let _ = reg.load_paths(&roots, None);
    }
    reg
}

/// 从会话日志读出消息文本（供 title / summary / compaction 使用）。
fn log_messages(dir: &std::path::Path, session: &str) -> Result<Vec<String>> {
    let path = jita_core::log_path(dir, session);
    let rp = jita_core::session_log::replay(&path)?;
    Ok(rp
        .records
        .iter()
        .map(|r| r.payload.to_string())
        .collect())
}

fn describe(reg: &AgentRegistry, id: &str) -> Result<serde_json::Value> {
    let agent: &AgentInfo = reg
        .get(id)
        .with_context(|| format!("未知 agent：{id}"))?;
    Ok(json!({
        "id": agent.id,
        "name": agent.name,
        "description": agent.description,
        "mode": agent.mode,
        "hidden": agent.hidden,
        "model": agent.model,
        "variant": agent.variant,
        "temperature": agent.temperature,
        "top_p": agent.top_p,
        "steps": agent.steps,
        "color": agent.color,
        "system": agent.system,
        "permissions": agent.permissions,
        "tools": agent.tools,
        "request_headers": agent.request_headers,
    }))
}

pub fn run(command: AgentCommand) -> Result<()> {
    match command {
        AgentCommand::List => {
            let project = std::env::current_dir()?;
            let reg = load(&project);
            let agents: Vec<serde_json::Value> = reg
                .all()
                .into_iter()
                .map(|a| json!({
                    "id": a.id,
                    "name": a.name,
                    "mode": a.mode,
                    "hidden": a.hidden,
                    "description": a.description,
                }))
                .collect();
            println!(
                "{}",
                json!({ "default": reg.default_id, "count": agents.len(), "agents": agents })
            );
            Ok(())
        }
        AgentCommand::Show { id } => {
            let project = std::env::current_dir()?;
            println!("{}", describe(&load(&project), &id)?);
            Ok(())
        }
        AgentCommand::Tools { agent } => {
            let project = std::env::current_dir()?;
            let reg = load(&project);
            let tools = ToolRegistry::all();
            let names: Vec<String> = match agent {
                Some(id) => {
                    let a = reg.get(&id).with_context(|| format!("未知 agent：{id}"))?;
                    tools
                        .allowed_descriptors(a)
                        .into_iter()
                        .map(|d| d.name)
                        .collect()
                }
                None => tools.names(),
            };
            println!("{}", json!({ "count": names.len(), "tools": names }));
            Ok(())
        }
        AgentCommand::Title { session, dir } => {
            let messages = log_messages(&dir, &session)?;
            let first = messages.first().map(String::as_str).unwrap_or("");
            println!(
                "{}",
                json!({
                    "session": session,
                    "title": jita_agent::session::title_from(first),
                    "prompt": jita_agent::session::title_prompt(first),
                })
            );
            Ok(())
        }
        AgentCommand::Summary { session, dir } => {
            let messages = log_messages(&dir, &session)?;
            println!(
                "{}",
                json!({
                    "session": session,
                    "summary": jita_agent::session::summary_from(&messages),
                    "prompt": jita_agent::session::summary_prompt(&messages),
                })
            );
            Ok(())
        }
        AgentCommand::Compact {
            session,
            dir,
            max_chars,
        } => {
            let messages = log_messages(&dir, &session)?;
            println!(
                "{}",
                json!({
                    "session": session,
                    "compaction": jita_agent::session::compact(&messages, max_chars),
                    "prompt": jita_agent::session::compaction_prompt(&messages),
                })
            );
            Ok(())
        }
        AgentCommand::Run {
            session,
            dir,
            workspace,
            steps,
            agent,
        } => {
            if let Some(id) = agent {
                // SAFETY: 在 `main` 分发阶段、尚未创建任何线程（GUI/tokio 运行时都还没启动）。
                // 会话服务在子进程/同进程内从 JITA_AGENT 读当前 agent。
                unsafe { std::env::set_var("JITA_AGENT", id) };
            }
            crate::dev::run(DevCommand::AgentRun {
                session,
                dir,
                workspace,
                steps,
                step_delay_ms: 0,
                checkpoints: false,
                container: false,
                browser: false,
                browser_seed: None,
                provider: false,
            })
        }
    }
}
