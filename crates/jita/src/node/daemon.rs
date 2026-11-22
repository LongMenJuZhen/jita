//! `jita daemon`：无头节点，前台运行。
//!
//! 启动 iroh 监听（`link` 的 `CLIENT_ALPN`），处理客户端直连的
//! `ClientRequest::{Command, ListSessions}`：指令进本地收件箱按 requestId
//! 去重后交给唯一的 [`OpExecutor`] 串行执行；会话列表每次现扫目录，
//! 新会话立刻可见。Ctrl-C 退出。
//!
//! 启动后向 stdout 打印一行 JSON（EndpointAddr 等），供客户端 / 测试连接；
//! 打印后立即 flush（stdout 接管道时是块缓冲）。

use anyhow::Result;
use iroh::{Endpoint, endpoint::presets};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use tokio::sync::Mutex;

use super::ops::OpExecutor;
use super::scan::scan_sessions;
use crate::link::CommandInbox;
use crate::link::node::{CLIENT_ALPN, ClientRequest, handle_connection};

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
    // 单 worker 串行执行，保证同一会话的指令顺序与「已有回合不排队」语义；
    // 执行器自身是跨重启的 requestId 去重真相。
    let executor = Arc::new(OpExecutor::new(dir.clone()));
    let (op_tx, op_rx) = mpsc::channel::<crate::link::ClientCommand>();
    std::thread::Builder::new()
        .name("jita-op-worker".into())
        .spawn({
            let executor = executor.clone();
            move || {
                for command in op_rx {
                    let request_id = command.request_id.clone();
                    let result = executor.execute(command.into_operation_request());
                    if let jita_protocol::ops::OperationResult::Err(e) = &result {
                        eprintln!("jita daemon: 指令 {request_id} 未成功: {e:?}");
                    }
                }
            }
        })?;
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
                let op_tx = op_tx.clone();
                tokio::spawn(async move {
                    if let Err(e) = serve_one(conn, &inbox, &dir, &op_tx).await {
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
    op_tx: &mpsc::Sender<crate::link::ClientCommand>,
) -> Result<()> {
    let summaries = scan_sessions(dir)?;
    let request = handle_connection(conn, inbox, &summaries).await?;
    if let ClientRequest::Command(command) = request {
        // 只派发这条连接刚收到的指令，不能把其他连接尚未取走的 pending 一起
        // 抢过来。重复 requestId 由执行器（含 ops.jsonl）返回首次结果。
        let _ = inbox.lock().await.take(&command.request_id);
        if op_tx.send(command).is_err() {
            anyhow::bail!("操作执行 worker 已退出");
        }
    }
    Ok(())
}
