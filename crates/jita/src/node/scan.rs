//! 扫描本机会话目录：把 `*.hlog` 重放成 `SessionSummary`。
//! `jita status`、daemon 的 `ListSessions`、GUI 初始状态共用这一份。

use anyhow::Result;
use jita_core::session_log;
use jita_protocol::{RecordKind, TaskMetrics};
use serde::Serialize;
use std::path::Path;

use super::LOCAL_NODE;
use crate::link::SessionSummary;

/// `jita status` 的会话投影：摘要 + 最后一回合指标。
#[derive(Clone, Debug, Serialize)]
pub struct SessionStatus {
    #[serde(flatten)]
    pub summary: SessionSummary,
    pub metrics: TaskMetrics,
}

pub fn scan_sessions(dir: &Path) -> Result<Vec<SessionSummary>> {
    let mut out = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        // 目录不存在：没有会话，不算错误（首次运行）
        Err(_) => return Ok(out),
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("hlog") {
            continue;
        }
        let session_id = match path.file_stem().and_then(|s| s.to_str()) {
            Some(s) => s.to_owned(),
            None => continue,
        };
        let rp = session_log::replay(&path)?;
        out.push(SessionSummary {
            session_id,
            last_seq: rp.next_seq,
            driver: Some(LOCAL_NODE.into()),
            epoch: rp.epoch,
        });
    }
    // 新建会话还没跑出日志时，UI 会落一个 `<session>.workspace` 种子文件。
    // 它也是磁盘上的真相：作为空会话出现在列表里，而不是界面内存状态。
    let with_log: std::collections::BTreeSet<String> = out
        .iter()
        .map(|s| s.session_id.clone())
        .collect();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("workspace") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if with_log.contains(id) {
                continue;
            }
            out.push(SessionSummary {
                session_id: id.to_owned(),
                last_seq: 0,
                driver: None,
                epoch: 0,
            });
        }
    }
    // 稳定顺序：按会话名排序，方便 status 输出与测试断言
    out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    Ok(out)
}

/// 状态输出专用：复用会话扫描，再读最后一条带指标快照的记录。
pub fn scan_session_statuses(dir: &Path) -> Result<Vec<SessionStatus>> {
    let sessions = scan_sessions(dir)?;
    let mut out = Vec::with_capacity(sessions.len());
    for summary in sessions {
        let path = jita_core::log_path(dir, &summary.session_id);
        let metrics = if path.exists() {
            let rp = session_log::replay(&path)?;
            rp.records
                .iter()
                .rev()
                .find_map(|r| r.metrics)
                // 旧日志没有指标字段：至少用已有记录推导总耗时/工具次数。
                .unwrap_or_else(|| {
                    let first_user = rp
                        .records
                        .iter()
                        .find(|r| r.kind == RecordKind::UserMessage)
                        .map(|r| r.ts_unix_ms);
                    let ended = rp.records.last().map(|r| r.ts_unix_ms);
                    TaskMetrics {
                        tool_calls: rp
                            .records
                            .iter()
                            .filter(|r| r.kind == RecordKind::ToolResult)
                            .count() as u64,
                        task_duration_ms: first_user
                            .zip(ended)
                            .map(|(a, b)| b.saturating_sub(a))
                            .unwrap_or(0),
                        ..Default::default()
                    }
                })
        } else {
            TaskMetrics::default()
        };
        out.push(SessionStatus { summary, metrics });
    }
    Ok(out)
}
