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
    // 多机：用节点身份监听客户端直连 + 复制两个 ALPN，本节点同时是热备。
    // 单机：与原来一样，只监听客户端直连。
    let multi = super::multi::MultiNode::load()?;
    let endpoint = match &multi {
        Some(m) => {
            jita_core::repl_live::bind_listener(
                m.secret,
                vec![CLIENT_ALPN.to_vec(), jita_core::repl_live::LIVE_ALPN.to_vec()],
            )
            .await?
        }
        None => {
            Endpoint::builder(presets::Minimal)
                .alpns(vec![CLIENT_ALPN.to_vec()])
                .bind()
                .await?
        }
    };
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
            "node": multi.as_ref().map(|m| m.node.as_str()).unwrap_or("local"),
            "multi": multi.is_some(),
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
    let hub = multi.map(|m| {
        let hub = jita_core::repl_live::StandbyHub::new(&dir, {
            let dir = dir.clone();
            move |session| replica_workspace(&dir, session)
        });
        tokio::spawn(standby_watch(m, hub.clone(), executor.clone()));
        hub
    });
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
                if conn.alpn() == jita_core::repl_live::LIVE_ALPN {
                    match &hub {
                        Some(hub) => {
                            let hub = hub.clone();
                            tokio::spawn(async move {
                                if let Err(e) = hub.serve(conn).await {
                                    eprintln!("jita daemon: 复制连接结束: {e}");
                                }
                            });
                        }
                        None => conn.close(1u32.into(), b"single node"),
                    }
                    continue;
                }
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

/// 副本会话的工作区：本机已有这个会话（例如旧 driver 回来）就用原来的，
/// 否则放在会话目录下，并写 `.workspace` 种子，让执行器和界面找到它。
fn replica_workspace(dir: &Path, session: &str) -> PathBuf {
    let seed = dir.join(format!("{session}.workspace"));
    if let Ok(text) = std::fs::read_to_string(&seed) {
        let text = text.trim();
        if !text.is_empty() {
            return PathBuf::from(text);
        }
    }
    let ws = dir.join("replicas").join(session);
    let _ = std::fs::create_dir_all(&ws);
    let _ = std::fs::write(&seed, ws.display().to_string());
    ws
}

/// 热备的后台循环（文档 02「租约与自动替补」）：
/// - 刷新名册，只接受已批准节点的复制连接；
/// - 副本 seq 变化时上报 coordinator（首次立即，之后不短于 30 秒），供它挑接管人；
/// - driver 安静超过 [`TAKEOVER_QUIET`]（没有批次也没有心跳）且会话没释放时，
///   每 2 秒查一次 coordinator：被授予租约（持有人是本节点、epoch 更新）就把
///   副本升级为 driver，用 driver 传来的参数续跑。
async fn standby_watch(
    multi: super::multi::MultiNode,
    hub: Arc<jita_core::repl_live::StandbyHub>,
    executor: Arc<OpExecutor>,
) {
    use jita_core::coordinator::CoordinatorClient as _;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    const TAKEOVER_QUIET: Duration = Duration::from_secs(10);
    const POLL_EVERY: Duration = Duration::from_secs(2);
    let report_every = Duration::from_millis(jita_arbiter::STANDBY_REPORT_MIN_MS);

    let mut peers_at: Option<Instant> = None;
    let mut reported: HashMap<String, (u64, Instant)> = HashMap::new();
    let mut polled: HashMap<String, Instant> = HashMap::new();
    let mut first = true;
    loop {
        // 第一次不等：尽快装好名册，driver 一连上就能被接受
        if !std::mem::take(&mut first) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        if peers_at.is_none_or(|t| t.elapsed() > Duration::from_secs(15)) {
            match multi.peers().await {
                Ok(peers) => {
                    hub.set_allowed(peers.into_iter().map(|p| (p.addr.id, p.name)).collect());
                    peers_at = Some(Instant::now());
                }
                Err(e) => eprintln!("jita daemon: 读取名册失败: {e}"),
            }
        }
        for s in hub.driving_sessions() {
            if !executor.turn_running(&s) {
                hub.stop_driving(&s);
            }
        }
        for v in hub.views() {
            let need_report = match reported.get(&v.session_id) {
                None => v.next_seq > 0,
                Some((seq, at)) => *seq != v.next_seq && at.elapsed() >= report_every,
            };
            if need_report {
                let client = multi.client.clone();
                let (sid, req) = (
                    v.session_id.clone(),
                    jita_protocol::coordinator::ReportRequest { node: multi.node.clone(), seq: v.next_seq },
                );
                let ok = tokio::time::timeout(
                    Duration::from_secs(10),
                    tokio::task::spawn_blocking(move || client.report(&sid, &req)),
                )
                .await;
                if matches!(ok, Ok(Ok(Ok(())))) {
                    reported.insert(v.session_id.clone(), (v.next_seq, Instant::now()));
                }
            }
            if v.released || v.quiet_for < TAKEOVER_QUIET {
                continue;
            }
            if polled.get(&v.session_id).is_some_and(|t| t.elapsed() < POLL_EVERY) {
                continue;
            }
            polled.insert(v.session_id.clone(), Instant::now());
            let client = multi.client.clone();
            let sid = v.session_id.clone();
            let status = tokio::time::timeout(
                Duration::from_secs(10),
                tokio::task::spawn_blocking(move || client.status(&sid)),
            )
            .await;
            let Ok(Ok(Ok(st))) = status else { continue };
            if !st.active {
                hub.mark_released(&v.session_id);
                continue;
            }
            if st.holder != multi.node || st.epoch <= v.epoch {
                continue;
            }
            let Some(spec) = v
                .run
                .clone()
                .and_then(|r| serde_json::from_value::<super::multi::RunSpec>(r).ok())
            else {
                eprintln!("jita daemon: {} 没有续跑参数，无法接管", v.session_id);
                continue;
            };
            // 接管：副本写 EpochBarrier（新 epoch），然后从副本日志续跑。
            // 未完成的工具调用按重做规则处理（内部重做、外部先核对）。
            let result = hub
                .promote(&v.session_id, st.epoch, &multi.node)
                .and_then(|()| executor.resume_session(&v.session_id, &spec));
            match result {
                Ok(()) => {
                    println!(
                        "{}",
                        json!({
                            "takeover": v.session_id,
                            "from": v.driver,
                            "epoch": st.epoch,
                            "from_seq": v.next_seq,
                        })
                    );
                    use std::io::Write as _;
                    let _ = std::io::stdout().flush();
                }
                Err(e) => eprintln!("jita daemon: 接管 {} 失败: {e}", v.session_id),
            }
        }
    }
}
