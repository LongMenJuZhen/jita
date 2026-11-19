use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use harness_protocol::RecordKind;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "harnessd", about = "Jita harness 节点守护进程")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// M0：单机 agent，跑一段确定性脚本（不依赖模型 API，便于故障注入）
    M0Run {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long, default_value_t = 24)]
        steps: usize,
        #[arg(long, default_value_t = 0)]
        step_delay_ms: u64,
    },
    /// M0（GDK 版）：用 goose-agent 的 StateMachine 驱动同一套会话日志
    GdkRun {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long, default_value_t = 24)]
        steps: usize,
        #[arg(long, default_value_t = 0)]
        step_delay_ms: u64,
        /// M1：每次工具调用后打 git tree 检查点并写入 workspace hash
        #[arg(long, default_value_t = false)]
        checkpoints: bool,
        /// M1：工具经 podman exec 在容器里执行
        #[arg(long, default_value_t = false)]
        container: bool,
        /// M1：经 CDP 导出浏览器登录状态（cookie/localStorage/标签页）
        #[arg(long, default_value_t = false)]
        browser: bool,
        /// 首次运行导入的初始登录状态 JSON（验收用）
        #[arg(long)]
        browser_seed: Option<PathBuf>,
        /// 用 goose-providers 真实调用模型（JITA_PROVIDER_BASE_URL / _API_KEY / _MODEL）
        #[arg(long, default_value_t = false)]
        provider: bool,
    },
    /// 重放会话日志并输出 JSON 摘要（验收测试用）
    Replay {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
    },
    /// 校验工作区与最近检查点是否一致（M1 验收用）
    Verify {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
    },
    /// 校验浏览器登录状态与会话日志里的 hash B 一致（M1 验收用）
    BrowserVerify {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
    },
    /// 从加密状态文件把登录状态导入容器里的 Chromium（接管语义，M1 验收用）
    BrowserRestore {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
    },
    /// 容器内 git/gh 薄包装的一次外部副作用（故障注入验收用真实子进程）
    ExternalOp {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        remote: PathBuf,
        #[arg(long)]
        key: String,
        #[arg(long)]
        op: String,
        /// verifiable | unverifiable
        #[arg(long)]
        class: String,
        #[arg(long)]
        command: String,
        #[arg(long)]
        lease_epoch: u64,
        #[arg(long, default_value_t = 0)]
        delay_ms: u64,
    },
    /// TUI 骨架：把会话时间线渲染成文本（M0 的终端视图，后续换成 ratatui）
    Tui {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::M0Run {
            session,
            dir,
            workspace,
            steps,
            step_delay_ms,
        } => {
            let report = harness_session::run_m0(&harness_session::M0Config {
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
        Command::GdkRun {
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
            let report = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(harness_session::gdk::run_gdk(&harness_session::M0Config {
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
                }))?;
            println!(
                "{}",
                json!({
                    "recovered_records": report.recovered_records,
                    "final_seq": report.final_seq,
                    "messages": report.messages,
                    "tool_calls": report.tool_calls,
                })
            );
        }
        Command::Replay { session, dir } => {
            let rp = harness_core::session_log::replay(&harness_core::log_path(&dir, &session))?;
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
        Command::Verify {
            session,
            dir,
            workspace,
        } => {
            let rp = harness_core::session_log::replay(&harness_core::log_path(&dir, &session))?;
            let cp = harness_core::checkpoint::Checkpointer::new(&workspace, &dir)?;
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
        Command::BrowserVerify {
            session,
            dir,
            workspace,
        } => {
            use harness_core::browser::{BrowserManager, DEFAULT_POOL_KEY};
            use harness_core::container::ContainerSession;
            let c = ContainerSession::new(&session, &workspace, &dir);
            c.ensure()?;
            let bm = BrowserManager::new(c, &dir, DEFAULT_POOL_KEY)?;
            let rp =
                harness_core::session_log::replay(&harness_core::log_path(&dir, &session))?;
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
        Command::BrowserRestore {
            session,
            dir,
            workspace,
        } => {
            use harness_core::browser::{BrowserManager, DEFAULT_POOL_KEY};
            use harness_core::container::ContainerSession;
            let c = ContainerSession::new(&session, &workspace, &dir);
            c.ensure()?;
            let bm = BrowserManager::new(c, &dir, DEFAULT_POOL_KEY)?;
            let rp =
                harness_core::session_log::replay(&harness_core::log_path(&dir, &session))?;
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
        Command::ExternalOp {
            socket,
            remote,
            key,
            op,
            class,
            command,
            lease_epoch,
            delay_ms,
        } => {
            use harness_protocol::SideEffectClass;
            use harness_core::side_effect::{GateClient, RemoteState};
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
        Command::Tui { session, dir } => {
            let rp = harness_core::session_log::replay(&harness_core::log_path(&dir, &session))?;
            render_timeline(&session, &rp.records);
        }
    }
    Ok(())
}

fn render_timeline(session: &str, records: &[harness_protocol::Record]) {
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

#[allow(dead_code)]
fn _unused(_p: &Path) {}
