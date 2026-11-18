//! M2 的 iroh 传输层（文档 01「节点之间用 iroh 组网，它能打洞穿透 NAT」）。
//!
//! 用真实的 iroh QUIC Endpoint 在 driver 与 standby 之间传复制批次；
//! 批次格式与本地目录传输完全一致（`replication::Batch`），因此
//! `StandbyReplicator` 的校验逻辑不用改，只是把「写本地 sync 目录」换成
//! 「经 QUIC 流发过去」。生产环境用 `presets::N0`（自动打洞 + 中继），
//! 本地验收用 `presets::Minimal` 直连，避免依赖外部中继服务。

use anyhow::{Context, Result, ensure};
use iroh::{Endpoint, EndpointAddr, endpoint::presets};
use std::path::Path;
// iroh 的 QUIC 流自带 read_to_end / write_all / finish，无需 tokio IO trait。

use crate::replication::{Batch, batch_path};

pub const REPL_ALPN: &[u8] = b"jita/repl/1";
const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;

pub async fn bind_standby() -> Result<Endpoint> {
    Ok(Endpoint::builder(presets::Minimal)
        .alpns(vec![REPL_ALPN.to_vec()])
        .bind()
        .await?)
}

pub async fn bind_driver() -> Result<Endpoint> {
    Ok(Endpoint::bind(presets::Minimal).await?)
}

/// standby 端：接受一条 QUIC 连接，在上面按序收 `count` 个批次写入
/// sync_dir，每个批次落盘后回 ack（文档 02「副本确认」）。
pub async fn serve_all(
    endpoint: &Endpoint,
    sync_dir: &Path,
    count: usize,
) -> Result<Vec<Batch>> {
    let incoming = endpoint.accept().await.context("iroh accept 已结束")?;
    let conn = incoming.await?;
    let mut received = Vec::new();
    for _ in 0..count {
        let (mut send, mut recv) = conn.accept_bi().await?;
        let bytes = recv.read_to_end(MAX_BATCH_BYTES).await?;
        let batch: Batch = serde_json::from_slice(&bytes).context("解析复制批次")?;
        std::fs::write(batch_path(sync_dir, batch.first_seq), &bytes)?;
        send.write_all(b"ok").await?;
        send.finish()?;
        received.push(batch);
    }
    // 等 driver 显式关闭连接后再释放 conn，避免对端仍在等 ack 时连接就没了。
    conn.closed().await;
    Ok(received)
}

/// driver 端：在一条 QUIC 连接上按序发送所有批次（每批次一个双向流）。
/// 连接一直持有到全部发完才释放，避免中途关闭连接让对端读到
/// "connection lost"。
pub async fn send_all(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    batches: &[Batch],
) -> Result<()> {
    let conn = endpoint.connect(addr, REPL_ALPN).await?;
    for batch in batches {
        let (mut send, mut recv) = conn.open_bi().await?;
        let bytes = serde_json::to_vec(batch)?;
        send.write_all(&bytes).await?;
        send.finish()?;
        let ack = recv.read_to_end(16).await?;
        ensure!(ack == b"ok", "standby 未确认批次 {}", batch.first_seq);
    }
    // 所有 ack 到齐后由 driver 显式关闭，standby 的 conn.closed() 才会返回。
    conn.close(0u32.into(), b"done");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::log_path;
    use crate::checkpoint::Checkpointer;
    use crate::replication::{StandbyReplicator, build_batch};
    use crate::session_log::SessionLog;
    use harness_protocol::{RecordKind, Seq, SideEffectClass};
    use serde_json::json;
    use std::path::PathBuf;

    fn tmp() -> PathBuf {
        std::env::temp_dir().join(format!(
            "harness-iroh-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[tokio::test]
    async fn iroh_quic_batch_transfer_is_byte_identical() {
        let root = tmp();
        let driver_dir = root.join("driver");
        let standby_dir = root.join("standby");
        let sync_dir = root.join("sync");
        let driver_ws = root.join("driver-ws");
        let standby_ws = root.join("standby-ws");
        std::fs::create_dir_all(&sync_dir).unwrap();
        std::fs::create_dir_all(&driver_ws).unwrap();
        let cp = Checkpointer::new(&driver_ws, &driver_dir).unwrap();
        let driver_log = log_path(&driver_dir, "s1");
        let (mut log, _) = SessionLog::open(&driver_log, "s1", 0).unwrap();

        let standby_ep = bind_standby().await.unwrap();
        let driver_ep = bind_driver().await.unwrap();
        let addr = standby_ep.addr();

        let n = 6usize;
        let mut batches = Vec::new();
        for i in 0..n {
            // 第 3 条带工作区检查点，验证快照也经 QUIC 传输并先于批次应用
            let tree = if i == 3 {
                std::fs::write(driver_ws.join("f.txt"), "snapshot\n").unwrap();
                Some(cp.snapshot().unwrap())
            } else {
                None
            };
            log.append(
                RecordKind::UserMessage,
                json!({"i": i}),
                |r| {
                    r.intent_key = Some(format!("k{i}"));
                    r.side_effect = Some(SideEffectClass::Internal);
                    r.workspace = tree;
                },
            )
            .unwrap();
            batches.push(build_batch(&driver_log, i as Seq, "s1", &driver_ws).unwrap());
        }

        // 一条 QUIC 连接上按顺序传 n 个批次
        let serve = tokio::spawn({
            let ep = standby_ep.clone();
            let dir = sync_dir.clone();
            async move { serve_all(&ep, &dir, n).await.unwrap() }
        });
        send_all(&driver_ep, addr, &batches).await.unwrap();
        let received = serve.await.unwrap();
        assert_eq!(received.len(), n, "所有批次都应经 QUIC 到达");
        assert_eq!(
            received.iter().map(|b| b.first_seq).collect::<Vec<_>>(),
            (0..n as Seq).collect::<Vec<_>>(),
            "批次 seq 必须按序"
        );

        let mut stb =
            StandbyReplicator::new(&sync_dir, "s1", &standby_dir, &standby_ws).unwrap();
        stb.sync().unwrap();
        assert_eq!(stb.last_seq(), n as Seq);
        assert_eq!(
            std::fs::read(&driver_log).unwrap(),
            std::fs::read(&stb.log_path).unwrap(),
            "iroh 传输后热备应与 driver 逐字节一致"
        );
        assert!(
            standby_ws.join("f.txt").exists(),
            "经 QUIC 传来的检查点应还原到热备工作区"
        );
        assert_eq!(
            std::fs::read_to_string(standby_ws.join("f.txt")).unwrap(),
            "snapshot\n"
        );

        standby_ep.close().await;
        driver_ep.close().await;
        let _ = std::fs::remove_dir_all(&root);
        println!("M2 iroh QUIC 验收通过：{n} 个批次经真实 QUIC 全部到达、最终逐字节一致 + 快照还原");
    }
}
