//! 开发 / 验收子命令的实现（文档 11：原 m0-run / gdk-run / … 改名收进 `dev`）。
//!
//! 只做参数消费与输出格式，逻辑都在 `jita-core` / `jita-session`。

pub mod coordinator_sim;

use anyhow::{Context, Result};
use jita_protocol::RecordKind;
use serde_json::{Value, json};
use std::collections::BTreeMap;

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
            let report = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(jita_session::gdk::run_gdk(&jita_session::M0Config {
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
                    "metrics": report.metrics,
                    "hook_events": report.hook_events,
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
        } => coordinator_sim::run(&coordinator_sim::SimOptions {
            port,
            setup_token,
            state,
            fail_after,
            clock_skew_ms,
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
