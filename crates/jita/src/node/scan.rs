//! 扫描本机会话目录：把 `*.hlog` 重放成 `SessionSummary`。
//! `jita status`、daemon 的 `ListSessions`、GUI 初始状态共用这一份。

use anyhow::Result;
use harness_core::session_log;
use std::path::Path;

use super::LOCAL_NODE;
use crate::link::SessionSummary;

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
    // 稳定顺序：按会话名排序，方便 status 输出与测试断言
    out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    Ok(out)
}
