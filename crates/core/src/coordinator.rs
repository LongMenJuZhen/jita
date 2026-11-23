//! 节点侧 coordinator 客户端与 DriverLease（文档 13 第 6 节）。
//!
//! - 只有一个本地可读状态 `{epoch, phase, external_allowed}`，用节点单调时钟
//!   按「最近一次成功续约 + TTL」计算，**热路径（日志写入 / 外部副作用闸门）不联网**；
//! - 续约在后台线程按 `HEARTBEAT_MS` 跑，失败按退避重试；
//! - 降级规则做成纯函数 `classify`，native 可测，不依赖真实网络。

use anyhow::Result;
use jita_arbiter::{DRIVER_ISOLATION_MS, HEARTBEAT_MS, LEASE_TTL_MS};
use jita_protocol::coordinator::{
    HealthReply, PoolNodesReply, RenewReply, RenewRequest, ReportRequest, StatusReply,
};
use jita_protocol::Epoch;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// 与 coordinator 的同步交互（真实 HTTP 客户端在阶段 4 接本地模拟器；
/// 测试用假实现，不联网）。
pub trait CoordinatorClient: Send + Sync {
    fn health(&self) -> Result<HealthReply>;
    fn renew(&self, session_id: &str, req: &RenewRequest) -> Result<RenewReply>;
    fn report(&self, session_id: &str, req: &ReportRequest) -> Result<()>;
    fn pool_nodes(&self) -> Result<PoolNodesReply>;
    /// driver 回合正常结束时释放租约（会话变空闲，不做自动替补）。
    fn release(&self, _session_id: &str, _req: &RenewRequest) -> Result<()> {
        anyhow::bail!("该 coordinator 客户端不支持释放租约")
    }
    /// 读会话的持有人 / epoch / 副本 seq（热备判断自己是否已被授予租约）。
    fn status(&self, _session_id: &str) -> Result<StatusReply> {
        anyhow::bail!("该 coordinator 客户端不支持查询会话状态")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenewOutcome {
    Ok { epoch: Epoch },
    Unreachable,
    Rejected,
    EpochAhead { epoch: Epoch },
    ClockSkew,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeasePhase {
    /// 未配置 coordinator：本地仲裁，外部操作不等副本确认
    Local,
    Connected,
    Degraded,
    Rejected,
    Forked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseStatus {
    pub epoch: Epoch,
    pub phase: LeasePhase,
    pub external_allowed: bool,
    pub note: String,
}

impl LeaseStatus {
    fn local(epoch: Epoch) -> Self {
        Self {
            epoch,
            phase: LeasePhase::Local,
            external_allowed: true,
            note: "单机 · 本地仲裁".into(),
        }
    }
}

/// 降级决策（文档 13 第 6 节的表）。`since_ok_ms` 用节点单调时钟算，
/// 不信 coordinator 或调用方的绝对时间戳。
pub fn classify(
    outcome: &RenewOutcome,
    has_peers: bool,
    since_ok_ms: u64,
    isolation_ms: u64,
) -> (LeasePhase, bool, &'static str) {
    match outcome {
        RenewOutcome::Ok { .. } => (LeasePhase::Connected, true, ""),
        RenewOutcome::Unreachable | RenewOutcome::ClockSkew => {
            if !has_peers {
                // 池里只有本节点：没有可替补的人，不暂停外部副作用
                (
                    LeasePhase::Degraded,
                    true,
                    "coordinator 不可达，但没有可替补的节点",
                )
            } else if since_ok_ms < isolation_ms {
                (
                    LeasePhase::Degraded,
                    true,
                    "续约失败，隔离期内外部操作继续",
                )
            } else {
                (
                    LeasePhase::Degraded,
                    false,
                    "coordinator 不可达 · 不能替补，外部操作暂停",
                )
            }
        }
        RenewOutcome::Rejected => (
            LeasePhase::Rejected,
            false,
            "本节点已被移出池或密钥不匹配",
        ),
        RenewOutcome::EpochAhead { .. } => (
            LeasePhase::Forked,
            false,
            "本节点已被替补，停止写入（文档 02 分叉处理）",
        ),
    }
}

pub struct DriverLease {
    /// 热备确认进度（多机时由复制推送任务更新）；外部副作用执行前等它确认意图
    replica: Option<Arc<crate::repl_live::ReplicaAck>>,
    status: Arc<Mutex<LeaseStatus>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    client: Option<Arc<dyn CoordinatorClient>>,
    session_id: String,
    node: String,
}

/// `DriverLease` 的只读状态句柄：外部副作用闸门等热路径只读它，
/// 不持有续约线程，也不触发任何网络请求。状态读不到时按最保守的
/// 「不可外部操作」处理，避免把分叉/被拒误判成可写。
#[derive(Clone)]
pub struct LeaseStatusHandle {
    status: Arc<Mutex<LeaseStatus>>,
}

impl LeaseStatusHandle {
    pub fn status(&self) -> LeaseStatus {
        match self.status.lock() {
            Ok(s) => s.clone(),
            Err(_) => LeaseStatus {
                epoch: 0,
                phase: LeasePhase::Rejected,
                external_allowed: false,
                note: "租约状态不可读，按最保守状态暂停外部操作".into(),
            },
        }
    }

    pub fn external_allowed(&self) -> bool {
        self.status().external_allowed
    }
}

impl DriverLease {
    /// 未配置 coordinator：完全本地，不创建客户端、不发任何请求。
    pub fn local(session_id: &str, epoch: Epoch) -> Self {
        Self {
            replica: None,
            status: Arc::new(Mutex::new(LeaseStatus::local(epoch))),
            stop: Arc::new(AtomicBool::new(false)),
            handle: None,
            client: None,
            session_id: session_id.to_owned(),
            node: "local".into(),
        }
    }

    /// 已配置：起后台续约线程。热路径只读 `status()`。
    pub fn start(
        session_id: &str,
        node: &str,
        epoch: Epoch,
        has_peers: bool,
        client: Arc<dyn CoordinatorClient>,
    ) -> Self {
        let status = Arc::new(Mutex::new(LeaseStatus {
            epoch,
            phase: LeasePhase::Connected,
            external_allowed: true,
            note: String::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_status = status.clone();
        let thread_stop = stop.clone();
        let thread_client = client.clone();
        let sid = session_id.to_owned();
        let n = node.to_owned();
        let handle = std::thread::spawn(move || {
            let mut last_ok = Instant::now();
            let mut current_epoch = epoch;
            loop {
                let outcome = match thread_client.renew(
                    &sid,
                    &RenewRequest {
                        node: n.clone(),
                        epoch: current_epoch,
                    },
                ) {
                    Ok(reply) if reply.ok => {
                        if reply.epoch > current_epoch {
                            RenewOutcome::EpochAhead { epoch: reply.epoch }
                        } else {
                            current_epoch = reply.epoch;
                            RenewOutcome::Ok { epoch: reply.epoch }
                        }
                    }
                    Ok(reply) => {
                        let err = reply.error.unwrap_or_default();
                        if err.contains("401") || err.contains("403") || err.contains("未授权") {
                            RenewOutcome::Rejected
                        } else if err.contains("时钟") {
                            RenewOutcome::ClockSkew
                        } else {
                            RenewOutcome::Unreachable
                        }
                    }
                    Err(_) => RenewOutcome::Unreachable,
                };
                if matches!(outcome, RenewOutcome::Ok { .. }) {
                    last_ok = Instant::now();
                }
                let (phase, external_allowed, note) = classify(
                    &outcome,
                    has_peers,
                    last_ok.elapsed().as_millis() as u64,
                    DRIVER_ISOLATION_MS,
                );
                if let Ok(mut s) = thread_status.lock() {
                    s.epoch = current_epoch;
                    s.phase = phase;
                    s.external_allowed = external_allowed;
                    s.note = note.into();
                }
                // 被拒 / 已被替补：不重试轰炸，拉长间隔
                let wait = match phase {
                    LeasePhase::Rejected | LeasePhase::Forked => HEARTBEAT_MS * 4,
                    LeasePhase::Degraded => HEARTBEAT_MS / 2,
                    _ => HEARTBEAT_MS,
                };
                if sleep_with_stop(&thread_stop, wait) {
                    break;
                }
            }
        });
        Self {
            replica: None,
            status,
            stop,
            handle: Some(handle),
            client: Some(client),
            session_id: session_id.to_owned(),
            node: node.to_owned(),
        }
    }

    pub fn status(&self) -> LeaseStatus {
        self.status.lock().map(|s| s.clone()).unwrap_or_else(|_| LeaseStatus::local(0))
    }

    /// 供外部副作用闸门读取的只读视图；与 `status()` 共享同一份状态。
    pub fn status_handle(&self) -> LeaseStatusHandle {
        LeaseStatusHandle { status: self.status.clone() }
    }

    /// 会话日志写入 / 外部副作用闸门只读这个本地状态，不联网。
    pub fn external_allowed(&self) -> bool {
        self.status().external_allowed
    }

    pub fn with_replica(mut self, ack: Arc<crate::repl_live::ReplicaAck>) -> Self {
        self.replica = Some(ack);
        self
    }

    pub fn replica(&self) -> Option<Arc<crate::repl_live::ReplicaAck>> {
        self.replica.clone()
    }

    pub fn client(&self) -> Option<&Arc<dyn CoordinatorClient>> {
        self.client.as_ref()
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DriverLease {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 按小片睡眠，让 stop() 能快速打断（不需要等满 8 秒）。
fn sleep_with_stop(stop: &AtomicBool, ms: u64) -> bool {
    let slices = (ms / 100).max(1);
    for _ in 0..slices {
        if stop.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// 本地状态里的 `valid_until`：最近一次成功续约 + TTL（单调时钟）。
pub fn valid_until_after_renew(last_ok: Instant) -> Instant {
    last_ok + Duration::from_millis(LEASE_TTL_MS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jita_protocol::coordinator::PoolNodesReply;
    use std::sync::atomic::AtomicUsize;

    struct FakeClient {
        calls: AtomicUsize,
        mode: &'static str,
    }

    impl CoordinatorClient for FakeClient {
        fn health(&self) -> Result<HealthReply> {
            Ok(HealthReply::new(0))
        }
        fn renew(&self, _s: &str, _r: &RenewRequest) -> Result<RenewReply> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match self.mode {
                "ok" => Ok(RenewReply { ok: true, epoch: 3, error: None }),
                "rejected" => Ok(RenewReply {
                    ok: false,
                    epoch: 3,
                    error: Some("401 未授权".into()),
                }),
                "epoch_ahead" => Ok(RenewReply { ok: true, epoch: 9, error: None }),
                _ => Err(anyhow::anyhow!("网络不可达")),
            }
        }
        fn report(&self, _s: &str, _r: &ReportRequest) -> Result<()> {
            Ok(())
        }
        fn pool_nodes(&self) -> Result<PoolNodesReply> {
            Ok(PoolNodesReply { nodes: vec![], setup_done: true })
        }
    }

    #[test]
    fn degradation_table_is_exact() {
        let ok = RenewOutcome::Ok { epoch: 1 };
        let down = RenewOutcome::Unreachable;
        // 未配置（单机）由 local() 表达，不走 classify
        assert_eq!(classify(&ok, true, 0, DRIVER_ISOLATION_MS).0, LeasePhase::Connected);
        // 单节点 + 不可达：继续运行，不暂停外部副作用
        assert_eq!(classify(&down, false, 100_000, DRIVER_ISOLATION_MS).1, true);
        // 多节点 + 不可达但仍在隔离期内
        assert_eq!(classify(&down, true, 1_000, DRIVER_ISOLATION_MS).1, true);
        // 多节点 + 不可达超过隔离期：外部操作暂停
        let (phase, allowed, _) = classify(&down, true, 20_000, DRIVER_ISOLATION_MS);
        assert_eq!(phase, LeasePhase::Degraded);
        assert!(!allowed);
        // 令牌/签名被拒：不重试轰炸
        let (phase, allowed, _) = classify(&RenewOutcome::Rejected, true, 0, DRIVER_ISOLATION_MS);
        assert_eq!(phase, LeasePhase::Rejected);
        assert!(!allowed);
        // coordinator epoch 更大：停止写入
        let (phase, allowed, _) = classify(&RenewOutcome::EpochAhead { epoch: 8 }, true, 0, DRIVER_ISOLATION_MS);
        assert_eq!(phase, LeasePhase::Forked);
        assert!(!allowed);
    }

    #[test]
    fn local_lease_never_creates_a_client() {
        let lease = DriverLease::local("s1", 1);
        assert!(lease.client().is_none());
        assert!(lease.external_allowed());
        assert_eq!(lease.status().phase, LeasePhase::Local);
        assert_eq!(lease.status().epoch, 1);
    }

    #[test]
    fn rejected_client_moves_status_without_network_flood() {
        let client = Arc::new(FakeClient { calls: AtomicUsize::new(0), mode: "rejected" });
        let mut lease = DriverLease::start("s1", "pc", 3, true, client.clone());
        std::thread::sleep(Duration::from_millis(250));
        let status = lease.status();
        assert_eq!(status.phase, LeasePhase::Rejected);
        assert!(!status.external_allowed);
        // 后台线程被拒后拉长间隔，不会每 100ms 打一次
        assert!(client.calls.load(Ordering::SeqCst) <= 2);
        lease.stop();
    }

    #[test]
    fn epoch_ahead_is_detected_as_fork() {
        let client = Arc::new(FakeClient { calls: AtomicUsize::new(0), mode: "epoch_ahead" });
        let mut lease = DriverLease::start("s1", "pc", 3, true, client);
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(lease.status().phase, LeasePhase::Forked);
        lease.stop();
    }

    #[test]
    fn valid_until_uses_monotonic_clock_plus_ttl() {
        let now = Instant::now();
        let until = valid_until_after_renew(now);
        assert_eq!(until.duration_since(now), Duration::from_millis(LEASE_TTL_MS));
    }
}
