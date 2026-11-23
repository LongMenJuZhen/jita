//! 开发 / 验收子命令的实现（文档 11：原 m0-run / gdk-run / … 改名收进 `dev`）。
//!
//! 只做参数消费与输出格式，逻辑都在 `jita-core` / `jita-session`。

pub mod coordinator_sim;

use anyhow::{Context, Result};
use jita_core::coordinator::{CoordinatorClient, DriverLease};
use jita_protocol::RecordKind;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use crate::cli::DevCommand;

pub fn run(cmd: DevCommand) -> Result<()> {
    match cmd {
        DevCommand::ScriptRun {
            session,
            dir,
            workspace,
            steps,
            step_delay_ms,
        } => {
            let report = jita_session::run_m0(&jita_session::M0Config {
                dir,
                session_id: session,
                workspace,
                steps,
                step_delay_ms,
                checkpoints: false,
                container: false,
                browser: false,
                browser_seed: None,
                provider: false,
            })?;
            println!(
                "{}",
                json!({
                    "recovered_records": report.recovered_records,
                    "torn_tail": report.torn_tail,
                    "redone": report.redone,
                    "executed": report.executed,
                    "final_seq": report.final_seq,
                })
            );
        }
        DevCommand::AgentRun {
            session,
            dir,
            workspace,
            steps,
            step_delay_ms,
            checkpoints,
            container,
            browser,
            browser_seed,
            provider,
        } => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let cfg = jita_session::M0Config {
                dir,
                session_id: session,
                workspace,
                steps,
                step_delay_ms,
                checkpoints,
                container,
                browser,
                browser_seed,
                provider,
            };
            let outcome = runtime.block_on(async move {
                let cancel = jita_session::gdk::new_cancel_token();
                let stopped = Arc::new(AtomicBool::new(false));
                install_signal_handlers(cancel.clone(), stopped.clone())?;
                let mut driver = MultiDriver::start(&cfg).await?;
                let lease = driver.as_mut().and_then(|d| d.lease.take());
                let report = jita_session::gdk::run_gdk_with_cancel_and_lease(
                    &cfg,
                    cancel,
                    lease,
                )
                .await;
                // 回合结束（正常完成或被停止）：追平热备、释放租约。出错时不释放，
                // 让租约过期后由热备接管（与进程崩溃同样处理）。
                if let Some(d) = driver {
                    d.finish(report.is_ok()).await;
                }
                Ok::<_, anyhow::Error>((report?, stopped.load(Ordering::SeqCst)))
            });
            // 取消后阻塞工具可能还卡在底层命令里。进程要按「停止」及时退出，
            // 不能为了等阻塞线程而无限挂住；工具自身的截止时间负责清理子进程。
            runtime.shutdown_timeout(Duration::from_millis(100));
            let (report, stopped_by_signal) = outcome?;
            println!(
                "{}",
                json!({
                    "recovered_records": report.recovered_records,
                    "final_seq": report.final_seq,
                    "messages": report.messages,
                    "tool_calls": report.tool_calls,
                    "metrics": report.metrics,
                    "hook_events": report.hook_events,
                    "stopped_by_signal": stopped_by_signal,
                })
            );
        }
        DevCommand::Replay { session, dir } => {
            let rp = jita_core::session_log::replay(&jita_core::log_path(&dir, &session))?;
            let mut intents: BTreeMap<String, usize> = BTreeMap::new();
            let mut results: BTreeMap<String, usize> = BTreeMap::new();
            for r in &rp.records {
                let key = r.intent_key.clone().unwrap_or_default();
                match r.kind {
                    RecordKind::ToolIntent => *intents.entry(key).or_default() += 1,
                    RecordKind::ToolResult => *results.entry(key).or_default() += 1,
                    _ => {}
                }
            }
            println!(
                "{}",
                json!({
                    "records": rp.records.len(),
                    "valid_len": rp.valid_len,
                    "truncated_at": rp.truncated_at,
                    "chain_valid": true,
                    "final_seq": rp.next_seq,
                    "epoch": rp.epoch,
                    "intents": intents,
                    "results": results,
                    "checkpoints": rp.records.iter().filter(|r| r.workspace.is_some()).count(),
                    "browser_checkpoints": rp.records.iter().filter(|r| r.browser.is_some()).count(),
                    "last_workspace": rp.records.iter().rev().find_map(|r| r.workspace.clone()),
                    "last_browser": rp.records.iter().rev().find_map(|r| r.browser.clone()),
                })
            );
        }
        DevCommand::Verify {
            session,
            dir,
            workspace,
        } => {
            let rp = jita_core::session_log::replay(&jita_core::log_path(&dir, &session))?;
            let cp = jita_core::checkpoint::Checkpointer::new(&workspace, &dir)?;
            let current = cp.snapshot()?;
            let last = rp.records.iter().rev().find_map(|r| r.workspace.clone());
            println!(
                "{}",
                json!({
                    "records": rp.records.len(),
                    "checkpoints": rp.records.iter().filter(|r| r.workspace.is_some()).count(),
                    "current_workspace": current,
                    "last_checkpoint": last,
                    "matches": last.as_deref() == Some(current.as_str()),
                })
            );
        }
        DevCommand::BrowserVerify {
            session,
            dir,
            workspace,
        } => {
            use jita_core::browser::{BrowserManager, DEFAULT_POOL_KEY};
            use jita_core::container::ContainerSession;
            let c = ContainerSession::new(&session, &workspace, &dir);
            c.ensure()?;
            let bm = BrowserManager::new(c, &dir, DEFAULT_POOL_KEY)?;
            let rp =
                jita_core::session_log::replay(&jita_core::log_path(&dir, &session))?;
            let b = rp
                .records
                .iter()
                .rev()
                .find_map(|r| r.browser.clone())
                .context("会话日志里没有浏览器检查点 B")?;
            let stored = bm.read_encrypted(&b)?;
            let matches = bm.verify(&b)?;
            println!(
                "{}",
                json!({
                    "browser_hash": b,
                    "matches_current_browser": matches,
                    "summary": BrowserManager::summary(&stored),
                })
            );
        }
        DevCommand::BrowserRestore {
            session,
            dir,
            workspace,
        } => {
            use jita_core::browser::{BrowserManager, DEFAULT_POOL_KEY};
            use jita_core::container::ContainerSession;
            let c = ContainerSession::new(&session, &workspace, &dir);
            c.ensure()?;
            let bm = BrowserManager::new(c, &dir, DEFAULT_POOL_KEY)?;
            let rp =
                jita_core::session_log::replay(&jita_core::log_path(&dir, &session))?;
            let b = rp
                .records
                .iter()
                .rev()
                .find_map(|r| r.browser.clone())
                .context("会话日志里没有浏览器检查点 B")?;
            let state = bm.restore(&b)?;
            println!(
                "{}",
                json!({
                    "restored_browser_hash": b,
                    "matches_current_browser": bm.verify(&b)?,
                    "summary": BrowserManager::summary(&state),
                })
            );
        }
        DevCommand::ExternalOp {
            socket,
            remote,
            key,
            op,
            class,
            command,
            lease_epoch,
            delay_ms,
        } => {
            use jita_protocol::SideEffectClass;
            use jita_core::side_effect::{GateClient, RemoteState};
            let side = if class == "verifiable" {
                SideEffectClass::ExternalVerifiable
            } else {
                SideEffectClass::ExternalUnverifiable
            };
            let client = GateClient::new(&socket);
            // 薄包装流程：begin（租约 + 意图）→ 执行远端副作用 → complete（完成）
            client.begin(&key, &command, side, &key, lease_epoch)?;
            // 两段窗口让故障注入能落在「意图已写、副作用未发生」和
            // 「副作用已发生、完成记录未写」这两种中间态。
            std::thread::sleep(std::time::Duration::from_millis(20));
            RemoteState { path: remote }.execute(&op, &key)?;
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            client.complete(&key, json!({ "ok": true }))?;
            println!("{}", json!({ "ok": true, "key": key }));
        }
        DevCommand::Tui { session, dir } => {
            let rp = jita_core::session_log::replay(&jita_core::log_path(&dir, &session))?;
            render_timeline(&session, &rp.records);
        }
        DevCommand::CoordinatorSim {
            port,
            setup_token,
            state,
            fail_after,
            clock_skew_ms,
            alarm,
        } => coordinator_sim::run(&coordinator_sim::SimOptions {
            port,
            setup_token,
            state,
            fail_after,
            clock_skew_ms,
            alarm,
        })?,
    }
    Ok(())
}

fn render_timeline(session: &str, records: &[jita_protocol::Record]) {
    let epoch = records.last().map(|r| r.epoch).unwrap_or(0);
    println!("┌─ session {session} · epoch {epoch} · seq {} ─", records.len());
    for r in records.iter().rev().take(24).rev() {
        let tag = match r.kind {
            RecordKind::UserMessage => "USER  ",
            RecordKind::AssistantMessage => "AGENT ",
            RecordKind::ToolIntent => "INTENT",
            RecordKind::ToolResult => "RESULT",
            RecordKind::Checkpoint => "CHECK ",
            RecordKind::EpochBarrier => "EPOCH ",
            RecordKind::ClientInstruction => "CLIENT",
        };
        let key = r.intent_key.as_deref().unwrap_or("-");
        let extra = r
            .workspace
            .as_deref()
            .map(|w| format!(" ws={w}"))
            .unwrap_or_default();
        let payload: Value = r.payload.clone();
        println!("│ [{:04}] {} {:<12}{} {}", r.seq, tag, key, extra, payload);
    }
    println!("└─ {} records total", records.len());
}

/// 第一次 SIGINT/SIGTERM：标记并取消当前回合，让状态机在写完当前工具调用后收尾。
/// 第二次：不再等待，立刻退出（运维/执行器的强制手段）。
#[cfg(unix)]
fn install_signal_handlers(
    cancel: jita_session::gdk::CancellationToken,
    stopped: Arc<AtomicBool>,
) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        tokio::select! {
            _ = sigint.recv() => {}
            _ = sigterm.recv() => {}
        }
        stopped.store(true, Ordering::SeqCst);
        cancel.cancel();
        tokio::select! {
            _ = sigint.recv() => {}
            _ = sigterm.recv() => {}
        }
        std::process::exit(130);
    });
    Ok(())
}

#[cfg(not(unix))]
fn install_signal_handlers(
    _cancel: jita_session::gdk::CancellationToken,
    _stopped: Arc<AtomicBool>,
) -> Result<()> {
    Ok(())
}

/// 多机 driver：真实租约 + 向热备实时推送会话（文档 02）。
/// 未配置 coordinator 时为 None，单机行为不变。
struct MultiDriver {
    lease: Option<DriverLease>,
    status: jita_core::coordinator::LeaseStatusHandle,
    client: Arc<dyn CoordinatorClient>,
    node: String,
    session: String,
    pusher: Option<jita_core::repl_live::Pusher>,
}

impl MultiDriver {
    async fn start(cfg: &jita_session::M0Config) -> Result<Option<Self>> {
        use crate::node::multi::{MultiNode, RunSpec};
        let Some(multi) = MultiNode::load()? else {
            return Ok(None);
        };
        let session = cfg.session_id.clone();
        let client = multi.dyn_client();
        // 名册只在启动时查一次；查不到时按最保守的「可能有替补节点」处理，
        // 避免多机断网时误放行外部副作用。
        let peers = multi.peers().await;
        let has_peers = peers.as_ref().map(|p| !p.is_empty()).unwrap_or(true);
        let peers = peers.unwrap_or_default();

        let caught = crate::node::multi::catch_up_before_turn(&cfg.dir, &session, &cfg.workspace).await?;
        // 开始回合 = 取得租约。空闲会话（上个 driver 已释放）由本节点接手时
        // coordinator 把 epoch 加 1；本地日志先写 EpochBarrier，之后的记录都带新 epoch。
        let log_epoch = existing_session_epoch(&cfg.dir, &session)?;
        let epoch = acquire(&client, &session, &multi.node, log_epoch).await?;
        if epoch > log_epoch {
            let path = jita_core::log_path(&cfg.dir, &session);
            if path.exists() {
                let (mut log, _) = jita_core::SessionLog::open(&path, &session, log_epoch)?;
                let mut info = serde_json::Map::new();
                info.insert("driver".into(), multi.node.clone().into());
                if let Some(prev) = caught.previous.clone() {
                    info.insert("claimed_from".into(), prev.into());
                }
                if let Some(f) = caught.forked.clone() {
                    info.insert("forked".into(), f.into());
                }
                log.set_epoch_with(epoch, info)?;
            }
        }
        let mut lease = DriverLease::start(&session, &multi.node, epoch, has_peers, client.clone());
        let mut pusher = None;
        if !peers.is_empty() {
            let endpoint = jita_core::repl_live::bind_dialer(multi.secret).await?;
            let run = serde_json::to_value(RunSpec::from_config(cfg))?;
            let p = jita_core::repl_live::Pusher::spawn(
                endpoint,
                peers.iter().map(|p| p.to_peer()).collect(),
                &jita_core::log_path(&cfg.dir, &session),
                &session,
                &cfg.workspace,
                Some(run),
            );
            lease = lease.with_replica(p.ack.clone());
            pusher = Some(p);
        }
        Ok(Some(Self {
            status: lease.status_handle(),
            lease: Some(lease),
            client,
            node: multi.node,
            session,
            pusher,
        }))
    }

    async fn finish(self, release: bool) {
        // 续约线程随租约对象一起在 run_gdk 结束时停掉；先追平再释放，
        // 热备拿到最后一条记录之后才知道会话空闲。
        if let Some(p) = &self.pusher {
            if !p.flush(Duration::from_secs(10)).await {
                eprintln!("jita agent-run: 回合结束时仍有记录没被热备确认");
            }
        }
        let status = self.status.status();
        let released = release
            && !matches!(
                status.phase,
                jita_core::coordinator::LeasePhase::Forked | jita_core::coordinator::LeasePhase::Rejected
            )
            && {
                let client = self.client.clone();
                let session = self.session.clone();
                let req = jita_protocol::coordinator::RenewRequest { node: self.node.clone(), epoch: status.epoch };
                matches!(
                    tokio::time::timeout(
                        Duration::from_secs(10),
                        tokio::task::spawn_blocking(move || client.release(&session, &req)),
                    )
                    .await,
                    Ok(Ok(Ok(())))
                )
            };
        if let Some(p) = self.pusher {
            p.finish(released.then_some(status.epoch)).await;
        }
    }
}

/// 开始回合时取得租约，返回本回合使用的 epoch。
/// - 拿到：用 coordinator 的 epoch（空闲会话被本节点接手时会加 1）；
/// - 另一个节点正在运行这个会话：报错退出，不写任何东西；
/// - coordinator 不可达或其他拒绝：沿用本地 epoch，交给续约线程按降级表处理
///   （内部工作继续，外部副作用按隔离期暂停）。
async fn acquire(
    client: &Arc<dyn CoordinatorClient>,
    session: &str,
    node: &str,
    log_epoch: u64,
) -> Result<u64> {
    let req = jita_protocol::coordinator::RenewRequest { node: node.to_owned(), epoch: log_epoch };
    let c = client.clone();
    let s = session.to_owned();
    let reply = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || c.renew(&s, &req)),
    )
    .await;
    match reply {
        Ok(Ok(Ok(r))) if r.ok => Ok(r.epoch.max(log_epoch)),
        Ok(Ok(Ok(r))) => {
            let c = client.clone();
            let s = session.to_owned();
            let status = tokio::time::timeout(
                Duration::from_secs(10),
                tokio::task::spawn_blocking(move || c.status(&s)),
            )
            .await;
            if let Ok(Ok(Ok(st))) = status {
                if st.active && st.holder != node && st.holder != jita_arbiter::BOOTSTRAP_HOLDER {
                    anyhow::bail!(
                        "会话 {session} 正由 {} 驱动（epoch {}），本节点不能同时运行",
                        st.holder,
                        st.epoch
                    );
                }
            }
            eprintln!(
                "jita agent-run: 租约被拒（{}），沿用本地 epoch {log_epoch}",
                r.error.unwrap_or_default()
            );
            Ok(log_epoch)
        }
        _ => Ok(log_epoch),
    }
}

/// 已有会话沿用日志里的 epoch；新会话从 coordinator 的引导 epoch 0 开始。
fn existing_session_epoch(dir: &Path, session: &str) -> Result<u64> {
    let path = jita_core::log_path(dir, session);
    if !path.exists() {
        return Ok(0);
    }
    Ok(jita_core::session_log::replay(&path)?.epoch)
}
