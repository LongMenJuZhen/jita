//! `jita` 入口：只做参数解析和分发（文档 11）。

use anyhow::Result;
use clap::Parser;
use jita::cli::{Cli, Command, McpCommand};

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Daemon { dir }) => {
            let dir = dir.unwrap_or_else(jita::node::default_sessions_dir);
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(jita::node::daemon::run(dir))
        }
        Some(Command::Status { dir }) => {
            let dir = dir.unwrap_or_else(jita::node::default_sessions_dir);
            let sessions = jita::node::scan::scan_session_statuses(&dir)?;
            println!(
                "{}",
                serde_json::json!({
                    "node": jita::node::LOCAL_NODE,
                    "sessions_dir": dir.display().to_string(),
                    "sessions": sessions,
                })
            );
            Ok(())
        }
        Some(Command::Dev { command: dev }) => jita::dev::run(dev),
        Some(Command::Cloud { command }) => jita::cloud::cli::run(command),
        Some(Command::Agent { command }) => jita::agent_cli::run(command),
        Some(Command::Mcp {
            command: McpCommand::Serve { dir },
        }) => {
            let dir = dir.unwrap_or_else(jita::node::default_sessions_dir);
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(jita::node::mcp::serve(dir))
        }
        Some(Command::Op { request, dir }) => {
            let dir = dir.unwrap_or_else(jita::node::default_sessions_dir);
            let request: jita_protocol::ops::OperationRequest = serde_json::from_str(&request)?;
            let executor = jita::node::ops::OpExecutor::new(dir);
            let result = executor.execute(request);
            println!("{}", serde_json::to_string(&result)?);
            Ok(())
        }
        None => run_gui(cli),
    }
}

/// 无参数默认动作：带 GUI 时打开窗口（阶段 4 起接本机节点数据），
/// 无头构建提示用 `jita daemon`。
fn run_gui(cli: Cli) -> Result<()> {
    #[cfg(feature = "gui")]
    {
        jita::gui::run(cli.open_settings)
            .map_err(|e| anyhow::anyhow!("窗口运行失败: {e}"))
    }
    #[cfg(not(feature = "gui"))]
    {
        let _ = cli;
        println!("此构建不带 GUI；用 `jita daemon` 启动无头节点");
        Ok(())
    }
}
