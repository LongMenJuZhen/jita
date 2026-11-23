//! 多机接力在界面上的投影（文档 02 第 5 步「S 已由 pc 接管」、「当前没有副本」、分叉会话）。
//! 只测界面读到的状态；真窗口验收见 docs/night-report.md。
#![cfg(feature = "gui")]

use jita::gui::node::{NodeHandle, TimelineRow};
use jita_core::SessionLog;
use jita_protocol::RecordKind;
use serde_json::json;

fn info(pairs: &[(&str, &str)]) -> serde_json::Map<String, serde_json::Value> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), json!(v))).collect()
}

#[test]
fn takeover_claim_fork_and_missing_replica_are_visible() {
    let dir = std::env::temp_dir().join(format!("jita-relay-gui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = jita_core::log_path(&dir, "relay");
    let (mut log, _) = SessionLog::open(&path, "relay", 0).unwrap();
    log.append(RecordKind::ClientInstruction, json!({"session_created": {"title": "接力任务"}}), |_| {})
        .unwrap();
    log.append(RecordKind::UserMessage, json!({"role": "user", "content": [{"type": "text", "text": "跑起来"}]}), |_| {})
        .unwrap();
    log.set_epoch_with(1, info(&[("driver", "pc"), ("takeover_from", "mac"), ("from_seq", "2")]))
        .unwrap();
    log.set_epoch_with(2, info(&[("driver", "mac"), ("claimed_from", "pc"), ("forked", "relay-fork3")]))
        .unwrap();
    log.append(RecordKind::UserMessage, json!({"role": "user", "content": [{"type": "text", "text": "推上去"}]}), |_| {})
        .unwrap();
    log.append(RecordKind::ClientInstruction, json!({"replica_absent": {"tool": "external_push"}}), |_| {})
        .unwrap();
    drop(log);
    std::fs::copy(&path, jita_core::log_path(&dir, "relay-fork3")).unwrap();

    let node = NodeHandle::new(dir.clone());
    let p = node.projection("relay");
    let epochs: Vec<_> = p
        .rows
        .iter()
        .filter_map(|r| match r {
            TimelineRow::Epoch { epoch, driver, takeover_from, claimed_from, forked, fork_discarded: false, .. } => {
                Some((*epoch, driver.clone(), takeover_from.clone(), claimed_from.clone(), forked.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        epochs,
        vec![
            (1, Some("pc".into()), Some("mac".into()), None, None),
            (2, Some("mac".into()), None, Some("pc".into()), Some("relay-fork3".into())),
        ]
    );
    assert_eq!(p.driver.as_deref(), Some("mac"), "顶栏显示当前 epoch 的 driver");
    assert!(p.replica_absent, "本回合外部操作没有副本确认");
    assert!(
        !p.rows.iter().any(|r| matches!(r, TimelineRow::Instruction(t) if t.contains("replica_absent"))),
        "提示走顶栏芯片，不以原始 JSON 出现在时间线"
    );

    let sessions = node.sessions();
    let fork = sessions.iter().find(|s| s.session_id == "relay-fork3").unwrap();
    assert_eq!(fork.parent.as_deref(), Some("relay"), "分叉会话挂在原会话下");
    assert_eq!(fork.title, "分叉 · 接力任务 @seq 3");

    // 丢弃分叉：agent 被拒；不是分叉的会话被拒；人执行后日志移到 discarded/
    use jita_protocol::ops::{Actor, OpError, Operation, OperationRequest, OperationResult};
    let by_agent = node.execute(OperationRequest {
        request_id: "agent-discard".into(),
        actor: Actor::Agent { session_id: "relay".into() },
        op: Operation::DiscardFork { session_id: "relay-fork3".into() },
    });
    assert!(matches!(by_agent, OperationResult::Err(OpError::Denied { .. })), "{by_agent:?}");
    assert!(node.discard_fork("relay").is_err(), "原会话不能当分叉丢弃");
    let moved = node.discard_fork("relay-fork3").unwrap();
    assert!(std::path::Path::new(&moved).exists(), "日志应移到 discarded/ 而不是删除");
    assert!(!node.sessions().iter().any(|s| s.session_id == "relay-fork3"));
    assert!(node.sessions().iter().any(|s| s.session_id == "relay"), "原会话不受影响");
    assert!(
        node.projection("relay").rows.iter().any(|r| matches!(r, TimelineRow::Epoch { fork_discarded: true, .. })),
        "时间线上的分叉提示应标为已丢弃"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
