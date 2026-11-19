//! `jita daemon`：无头节点，前台运行。
//!
//! 启动 iroh 监听（`link` 的 `CLIENT_ALPN`），处理客户端直连的
//! `ClientRequest::{Command, ListSessions}`：指令进本地收件箱按 requestId
//! 去重；会话列表每次现扫目录，新会话立刻可见。Ctrl-C 退出。
//!
//! 启动后向 stdout 打印一行 JSON（EndpointAddr 等），供客户端 / 测试连接；
//! 打印后立即 flush（stdout 接管道时是块缓冲）。

use anyhow::Result;
use iroh::{Endpoint, endpoint::presets};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

use super::scan::scan_sessions;
use crate::link::node::{CLIENT_ALPN, handle_connection};
use crate::link::CommandInbox;

pub async fn run(dir: PathBuf) -> Result<()> {
    let endpoint = Endpoint::builder(presets::Minimal)
        .alpns(vec![CLIENT_ALPN.to_vec()])
        .bind()
        .await?;
    let addr = endpoint.addr();
    // 启动行：客户端用 EndpointAddr 直连（docs/05）。
    // addrs 里区分 IP 直连与 relay；字符串化便于人读和测试解析。
    let direct: Vec<String> = addr
        .addrs
        .iter()
        .filter_map(|a| match a {
            iroh::TransportAddr::Ip(s) => Some(s.to_string()),
            _ => None,
        })
        .collect();
    let relay: Option<String> = addr.addrs.iter().find_map(|a| match a {
        iroh::TransportAddr::Relay(r) => Some(r.to_string()),
        _ => None,
    });
    println!(
        "{}",
        json!({
            "node": "local",
            // 完整 EndpointAddr：客户端 / 测试直接反序列化后 connect
            "endpoint_addr": serde_json::to_value(&addr)?,
            "direct_addrs": direct,
            "relay_addr": relay,
            "sessions_dir": dir.display().to_string(),
        })
    );
    use std::io::Write as _;
    std::io::stdout().flush()?;

    let inbox: Arc<Mutex<CommandInbox>> = Arc::new(Mutex::new(CommandInbox::new()));
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("jita daemon: Ctrl-C 退出");
                break;
            }
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break };
                let conn = match incoming.await {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("jita daemon: 连接建立失败: {e}");
                        continue;
                    }
                };
                // 每条连接在后台处理；ListSessions 现扫目录
                let inbox = inbox.clone();
                let dir = dir.clone();
                tokio::spawn(async move {
                    if let Err(e) = serve_one(conn, &inbox, &dir).await {
                        eprintln!("jita daemon: 处理请求失败: {e}");
                    }
                });
            }
        }
    }
    Ok(())
}

async fn serve_one(
    conn: iroh::endpoint::Connection,
    inbox: &Arc<Mutex<CommandInbox>>,
    dir: &Path,
) -> Result<()> {
    let summaries = scan_sessions(dir)?;
    handle_connection(conn, inbox, &summaries).await?;
    Ok(())
}
