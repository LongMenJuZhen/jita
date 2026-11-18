//! M3 端到端（文档 02「自动替补的步骤」/ 07 验收门槛）：
//! driver 掉线 → 租约过期 → coordinator 在原子事务里 epoch+1 并把租约交给
//! 副本最新的热备 → 新 driver 从检查点继续写。旧 driver 的续约与批次被拒。
//!
//! 本地用 `LeaseArbiter` 模拟 SessionDO（可注入时钟），复制链路用 M2 的
//! 本地传输；接 Cloudflare DO / iroh 时语义不变。

use anyhow::{Context, Result};
use harness_coordinator::{DO_RESTART_GRACE_MS, LEASE_TTL_MS, LeaseArbiter};
use harness_protocol::{RecordKind, SideEffectClass};
use harnessd::{
    agent::log_path,
    checkpoint::Checkpointer,
    recovery,
    replication::{DriverReplicator, StandbyReplicator},
    session_log::{self, SessionLog},
};
use serde_json::json;
use std::path::PathBuf;

#[test]
fn driver_failover_continues_session_with_new_epoch() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "harness-m3-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let driver_dir: PathBuf = root.join("driver");
    let standby_dir: PathBuf = root.join("standby");
    let sync_dir: PathBuf = root.join("sync");
    let driver_ws: PathBuf = root.join("driver-ws");
    let standby_ws: PathBuf = root.join("standby-ws");
    std::fs::create_dir_all(&driver_ws)?;
    let _cp = Checkpointer::new(&driver_ws, &driver_dir)?;
    let driver_log = log_path(&driver_dir, "s1");
    let (mut log, _) = SessionLog::open(&driver_log, "s1", 0)?;

    // coordinator：s1 由 mac-vm 持有 epoch 3 的租约
    let mut arb = LeaseArbiter::new("s1", "mac-vm", 3, 0);
    log.set_epoch(3)?; // EpochBarrier，seq 0
    for i in 0..4 {
        log.append(RecordKind::UserMessage, json!({"i": i}), |_| {})?;
    }
    // 掉线时被打断的调用：只有意图、没有完成记录
    log.append(
        RecordKind::ToolIntent,
        json!({"tool": "write_file", "args": {"path": "x.txt"}}),
        |r| {
            r.intent_key = Some("call-x".into());
            r.side_effect = Some(SideEffectClass::Internal);
        },
    )?;
    let driver_seq_before = log.next_seq();

    // 复制到热备 pc
    let mut drv = DriverReplicator::new(&sync_dir, "s1", &driver_ws)?;
    let mut stb = StandbyReplicator::new(&sync_dir, "s1", &standby_dir, &standby_ws)?;
    drv.push_all(&driver_log)?;
    stb.sync()?;
    assert_eq!(
        std::fs::read(&driver_log)?,
        std::fs::read(&stb.log_path)?,
        "掉线前热备应与 driver 逐字节一致"
    );
    arb.report_replica("mac-vm", driver_seq_before);
    arb.report_replica("pc", stb.last_seq());

    // driver 掉线：租约过期，唯一的原子交接步骤
    let t = LEASE_TTL_MS + DO_RESTART_GRACE_MS;
    assert!(arb.expired(t));
    let h = arb.handover(t)?;
    assert_eq!(h.to, "pc", "应把租约交给副本最新的热备");
    assert_eq!(h.old_epoch, 3);
    assert_eq!(h.new_epoch, 4);
    // 第一道保险：旧 driver 续约被拒、批次被拒收
    assert!(arb.renew("mac-vm", 3, t).is_err());
    assert!(!arb.accepts(3));

    // 热备成为新 driver：从自己的副本继续，epoch 4
    let mut new_log = stb.promote(4)?;
    let rp = session_log::replay(&stb.log_path)?;
    let plan = recovery::plan(&rp.records)?;
    assert_eq!(plan.pending.len(), 1, "被打断的调用应进入恢复计划");
    assert_eq!(plan.pending[0].intent_key.as_deref(), Some("call-x"));
    // 内部操作直接重做一次，补上完成记录
    new_log.append(RecordKind::ToolResult, json!({"result": "redone"}), |r| {
        r.intent_key = Some("call-x".into());
    })?;
    for i in 0..3 {
        new_log.append(RecordKind::UserMessage, json!({"after": i}), |_| {})?;
    }

    // 最终校验：链完整、epoch 非递减、不丢不重
    let rp = session_log::replay(&stb.log_path)?;
    assert!(rp.truncated_at.is_none());
    let epochs: Vec<_> = rp.records.iter().map(|r| r.epoch).collect();
    assert!(
        epochs.windows(2).all(|w| w[1] >= w[0]),
        "epoch 不得回退: {epochs:?}"
    );
    assert!(epochs.contains(&4), "接管后应出现新 epoch");
    let intents = rp
        .records
        .iter()
        .filter(|r| r.kind == RecordKind::ToolIntent && r.intent_key.as_deref() == Some("call-x"))
        .count();
    let results = rp
        .records
        .iter()
        .filter(|r| r.kind == RecordKind::ToolResult && r.intent_key.as_deref() == Some("call-x"))
        .count();
    assert_eq!((intents, results), (1, 1), "被打断的调用最多重做一次");
    assert!(
        rp.records.len() > driver_seq_before as usize,
        "掉线前的已提交记录不能丢"
    );
    assert_eq!(rp.records.last().unwrap().epoch, 4);

    eprintln!(
        "M3 替补验收通过：epoch 3 -> 4，mac-vm -> pc，{} 条记录，\
         被打断调用 1 意图 + 1 完成，epoch 序列 {:?}",
        rp.records.len(),
        epochs
    );
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn coordinator_rejects_stale_driver_after_handover() -> Result<()> {
    let mut arb = LeaseArbiter::new("s1", "mac-vm", 3, 0);
    arb.report_replica("mac-vm", 10);
    arb.report_replica("pc", 9);
    let t = LEASE_TTL_MS + DO_RESTART_GRACE_MS;
    arb.handover(t).context("handover")?;
    assert!(arb.renew("mac-vm", 3, t + 1).is_err(), "旧 driver 续约必须被拒");
    let fork = arb.stale_driver_returns(3, 12)?;
    assert_eq!(fork.fork_from_seq, 12, "未推送的提交应保留为分叉");
    Ok(())
}
