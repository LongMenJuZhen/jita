//! 从单机升级到多机、以及退回单机（文档 13 第 7 节）。
//!
//! - 选「先暂停再迁」：迁移前给运行中的会话落 `.paused` 标记，driver 读到后
//!   完成当前工具调用即暂停写入，迁完删除标记；中途 kill 后重启也能清理。
//! - 退回单机：把 coordinator 当前的 epoch 导回本地仲裁（**取较大值**），
//!   再删 `coordinator.toml`；coordinator 不可达时拒绝断开，避免 epoch 倒退。
//! - 不删 Cloudflare 上的 Worker（销毁是 `jita cloud destroy`，需二次确认）。

use anyhow::{Context, Result, bail};
use jita_arbiter::local::LocalArbiter;
use jita_protocol::Epoch;
use std::path::{Path, PathBuf};

use crate::cloud::http_client::HttpCoordinatorClient;
use crate::link::SessionSummary;
use jita_core::config;

/// epoch 合并规则：只允许前进，不允许倒退。
pub fn merge_epoch(local: Epoch, remote: Epoch) -> Epoch {
    local.max(remote)
}

fn paused_path(dir: &Path, session_id: &str) -> PathBuf {
    dir.join(format!("{session_id}.paused"))
}

/// 先暂停再迁：给每个会话落一个标记文件。
pub fn pause(dir: &Path, sessions: &[SessionSummary]) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let mut paths = Vec::new();
    for s in sessions {
        let p = paused_path(dir, &s.session_id);
        std::fs::write(&p, b"migration in progress\n")?;
        paths.push(p);
    }
    Ok(paths)
}

/// 迁移完成（或中途 kill 后重启）清理所有暂停标记。
pub fn resume(dir: &Path, sessions: &[SessionSummary]) -> Result<()> {
    for s in sessions {
        let p = paused_path(dir, &s.session_id);
        if p.exists() {
            std::fs::remove_file(&p)?;
        }
    }
    Ok(())
}

pub fn any_paused(dir: &Path, sessions: &[SessionSummary]) -> bool {
    sessions.iter().any(|s| paused_path(dir, &s.session_id).exists())
}

/// 本地待迁移会话的 epoch / seq（来自日志，不另造状态）。
pub fn upgrade_plan(sessions: &[SessionSummary]) -> Vec<(String, Epoch, u64)> {
    sessions
        .iter()
        .map(|s| (s.session_id.clone(), s.epoch, s.last_seq))
        .collect()
}

/// 从 coordinator 拉每个会话的 epoch。不可达时返回 Err（拒绝断开）。
pub fn remote_epochs(client: &HttpCoordinatorClient, sessions: &[SessionSummary]) -> Result<Vec<(String, Epoch)>> {
    let mut out = Vec::new();
    for s in sessions {
        let status = client.status_signed(&s.session_id)?;
        out.push((s.session_id.clone(), status.epoch));
    }
    Ok(out)
}

/// 退回单机：epoch 取较大值写回本地仲裁，然后删配置。
pub fn disconnect(
    config_path: &Path,
    sessions_dir: &Path,
    epochs: &[(String, Epoch)],
) -> Result<Vec<(String, Epoch, Epoch)>> {
    if !config_path.exists() {
        bail!("未配置 coordinator，当前本来就是单机");
    }
    let mut arbiter = LocalArbiter::open(&sessions_dir.join("arbiter.db"), "local")?;
    let mut report = Vec::new();
    for (session_id, remote) in epochs {
        let local = arbiter.epoch(session_id)?;
        let merged = merge_epoch(local, *remote);
        arbiter.set_epoch_at_least(session_id, merged)?;
        report.push((session_id.clone(), local, merged));
    }
    std::fs::remove_file(config_path)
        .with_context(|| format!("删除 {}", config_path.display()))?;
    Ok(report)
}

/// `jita cloud disconnect` 的完整流程（GUI 的「断开」也走子进程复用）。
pub fn disconnect_command(force: bool) -> Result<serde_json::Value> {
    let config_path = config::coordinator_config_path();
    let Some(settings) = config::effective_coordinator() else {
        return Ok(serde_json::json!({"ok": true, "mode": "single", "note": "当前本来就是单机"}));
    };
    let dir = crate::node::default_sessions_dir();
    let sessions = crate::node::scan::scan_sessions(&dir).unwrap_or_default();
    let identity = crate::cloud::cli::load_identity_public(&settings.node_name)?;
    let client = HttpCoordinatorClient::new(&settings.url, &settings.node_name, identity);
    let epochs = if force {
        Vec::new()
    } else {
        remote_epochs(&client, &sessions).map_err(|e| {
            anyhow::anyhow!(
                "coordinator 不可达，拒绝退回单机以免 epoch 倒退：{e}；请用 jita cloud status 检查，或 jita cloud disconnect --force 明确承担风险"
            )
        })?
    };
    let report = disconnect(&config_path, &dir, &epochs)?;
    Ok(serde_json::json!({
        "ok": true,
        "mode": "single",
        "note": if force { "强制断开：未导回 epoch，本地 epoch 未变" } else { "已把 coordinator epoch 导回本地仲裁（取较大值）并删除配置" },
        "epochs": report.iter().map(|(id, local, merged)| serde_json::json!({
            "session": id, "local": local, "merged": merged,
        })).collect::<Vec<_>>(),
    }))
}
