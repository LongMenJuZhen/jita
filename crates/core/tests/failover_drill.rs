//! M3 端到端故障注入演练（docs/07）：「断开 mac 网络后 30 秒内 pc 接管」。
//!
//! 两个节点目录（mac-vm / pc）+ 真实 iroh QUIC 复制 + 真实租约 TTL 计时：
//! 1. driver(mac-vm, epoch 3) 写会话日志，经 iroh 把批次复制到 standby(pc)；
//! 2. 模拟 driver 掉线（不再续约），记录时间戳；
//! 3. 真实等待租约过期（20s TTL + 5s DO 宽限）；
//! 4. coordinator 原子交接 epoch 4、holder=pc；
//! 5. 旧 driver 残留的 epoch 3 批次被热备拒收；
//! 6. pc 从自己的副本 promote 成新 driver，继续写（epoch 4）；
//! 7. 断言整个接管 < 30s、日志链完好、epoch 不回退、已提交记录不丢。
//!
//! 说明：同主机两个节点目录 + iroh 直连（本地替身），不是真跨物理机；
//! 登录状态跨 Chromium 重启的「不用重登」由 tests/checkpoint.rs 单独验收。

use anyhow::Result;
use jita_arbiter::{DO_RESTART_GRACE_MS, LEASE_TTL_MS, LeaseArbiter};
use jita_protocol::{Record, RecordKind, encode_frame};
use jita_core::{
    checkpoint::Checkpointer,
    iroh_repl::{bind_driver, bind_standby, send_all, serve_all},
    log_path,
    replication::{Batch, StandbyReplicator, batch_path, build_batch},
    session_log::{self, SessionLog},
};
use serde_json::json;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

#[tokio::test(flavor = "multi_thread")]
async fn m3_driver_outage_is_taken_over_within_30_seconds() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "jita-drill-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let driver_dir = root.join("mac-vm");
    let standby_dir = root.join("pc");
    let sync_dir = root.join("sync");
    let driver_ws = root.join("mac-vm-workspace");
    let standby_ws = root.join("pc-workspace");
    for d in [&driver_dir, &standby_dir, &sync_dir, &driver_ws, &standby_ws] {
        std::fs::create_dir_all(d)?;
    }
    let cp = Checkpointer::new(&driver_ws, &driver_dir)?;
    let driver_log = log_path(&driver_dir, "s1");

    // ---- 1. driver(mac-vm) 持有 epoch 3 的租约，写 5 条记录 ----
    let (mut log, _) = SessionLog::open(&driver_log, "s1", 3)?;
    let n = 5usize;
    let mut batches = Vec::new();
    for i in 0..n {
        let tree = if i == 3 {
            std::fs::write(driver_ws.join("checkpoint.txt"), "before outage\n")?;
            Some(cp.snapshot()?)
        } else {
            None
        };
        log.append(RecordKind::UserMessage, json!({"i": i}), |r| {
            r.intent_key = Some(format!("k{i}"));
            r.workspace = tree;
        })?;
        batches.push(build_batch(&driver_log, i as u64, "s1", &driver_ws)?);
    }
    let driver_seq = log.next_seq();

    // ---- 2. 经真实 iroh QUIC 复制到 pc ----
    let standby_ep = bind_standby().await?;
    let driver_ep = bind_driver().await?;
    let serve = tokio::spawn({
        let ep = standby_ep.clone();
        let dir = sync_dir.clone();
        async move { serve_all(&ep, &dir, n).await }
    });
    send_all(&driver_ep, standby_ep.addr(), &batches).await?;
    let received = serve.await??;
    assert_eq!(received.len(), n, "所有批次都应经 QUIC 到达 pc");
    standby_ep.close().await;
    driver_ep.close().await;

    let mut standby = StandbyReplicator::new(&sync_dir, "s1", &standby_dir, &standby_ws)?;
    standby.sync()?;
    assert_eq!(
        std::fs::read(&driver_log)?,
        std::fs::read(&standby.log_path)?,
        "掉线前 pc 的副本应与 mac-vm 逐字节一致"
    );
    assert!(
        standby_ws.join("checkpoint.txt").exists(),
        "工作区检查点也应复制到 pc"
    );

    // ---- 3. coordinator：租约、副本 seq ----
    let mut arb = LeaseArbiter::new("s1", "mac-vm", 3, now_ms());
    arb.report_replica("mac-vm", driver_seq);
    arb.report_replica("pc", standby.last_seq());

    // ---- 4. 模拟 driver 断网：不再续约，开始计时 ----
    let outage_start = Instant::now();
    drop(log); // driver 进程消失
    tokio::time::sleep(Duration::from_millis(LEASE_TTL_MS + DO_RESTART_GRACE_MS + 200)).await;
    let takeover_ms = outage_start.elapsed().as_millis() as u64;
    assert!(arb.expired(now_ms()), "租约应已过期");

    // ---- 5. 原子交接 epoch 3 -> 4 ----
    let handover = arb.handover(now_ms())?;
    assert_eq!(handover.to, "pc");
    assert_eq!((handover.old_epoch, handover.new_epoch), (3, 4));
    assert!(arb.renew("mac-vm", 3, now_ms()).is_err(), "旧 driver 续约必须被拒");

    // 旧 driver 没死透，残留一个 epoch 3 的批次 → 热备拒收
    let next_seq = standby.last_seq();
    let stale_frame = encode_frame(&Record::new(
        next_seq,
        3,
        "s1",
        now_ms(),
        RecordKind::UserMessage,
        json!({"stale": true}),
    ));
    let stale = Batch {
        session_id: "s1".into(),
        first_seq: next_seq,
        last_seq: next_seq,
        epoch: 3,
        frames: stale_frame,
        workspace_tree: None,
        snapshot_tar: None,
        browser_blob: None,
        run: None,
    };
    std::fs::write(batch_path(&sync_dir, next_seq), serde_json::to_vec(&stale)?)?;
    standby.current_epoch = 4; // 新 driver 告知热备新 epoch
    let err = standby.sync().unwrap_err();
    assert!(
        err.to_string().contains("拒收旧 epoch"),
        "旧 driver 的批次必须被拒: {err}"
    );
    assert_eq!(
        std::fs::read(&driver_log)?,
        std::fs::read(&standby.log_path)?,
        "被拒批次不能污染副本"
    );

    // ---- 6. pc 从副本 promote 成新 driver，继续写 ----
    let mut new_driver = standby.promote(4)?;
    for i in 0..3 {
        new_driver.append(RecordKind::UserMessage, json!({"after_failover": i}), |_| {})?;
    }
    let total_ms = outage_start.elapsed().as_millis() as u64;
    assert!(
        total_ms < 30_000,
        "接管必须在 30 秒内完成，实际 {total_ms} ms"
    );

    // ---- 7. 校验 ----
    let rp = session_log::replay(&standby.log_path)?;
    assert!(rp.truncated_at.is_none());
    let epochs: Vec<u64> = rp.records.iter().map(|r| r.epoch).collect();
    assert!(
        epochs.windows(2).all(|w| w[1] >= w[0]),
        "epoch 不得回退: {epochs:?}"
    );
    assert_eq!(*epochs.last().unwrap(), 4, "新 driver 写入的记录应带 epoch 4");
    assert!(
        rp.records.len() > driver_seq as usize,
        "掉线前的已提交记录不能丢"
    );
    // 旧 epoch 的记录仍在（分叉前历史），但没有重复
    assert_eq!(
        rp.records.iter().filter(|r| r.epoch == 3).count() as u64,
        driver_seq,
        "epoch 3 的已提交记录应完整保留"
    );

    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "M3 断网接管演练通过：epoch 3 -> 4（mac-vm -> pc），\
         租约过期判定 {takeover_ms} ms，全程 {total_ms} ms < 30s，\
         {} 条记录，旧 epoch 批次被拒，pc 从副本继续写入",
        rp.records.len()
    );
    Ok(())
}
