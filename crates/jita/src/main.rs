//! `jita` 入口：只做参数解析和分发（文档 11）。

use anyhow::Result;
use clap::Parser;
use jita::cli::{Cli, Command};

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Daemon) => {
            // 阶段 4 接入 iroh 监听与 ClientRequest 处理；先给出明确占位
            println!("jita daemon：尚未接入 iroh 监听（阶段 4）；当前可用 `jita dev` 子命令跑会话");
            Ok(())
        }
        Some(Command::Status) => {
            println!("jita status：尚未实现（阶段 4 扫描会话目录）");
            Ok(())
        }
        Some(Command::Dev { command: dev }) => jita::dev::run(dev),
        None => run_gui(cli),
    }
}

/// 无参数默认动作：带 GUI 时打开窗口（阶段 4 起接本机节点数据），
/// 无头构建提示用 `jita daemon`。
fn run_gui(cli: Cli) -> Result<()> {
    #[cfg(feature = "gui")]
    {
        jita::gui::app::run(cli.smoke_frames.unwrap_or(0), cli.open_settings)
            .map_err(|e| anyhow::anyhow!("窗口运行失败: {e}"))
    }
    #[cfg(not(feature = "gui"))]
    {
        let _ = cli;
        println!("此构建不带 GUI；用 `jita daemon` 启动无头节点");
        Ok(())
    }
}
