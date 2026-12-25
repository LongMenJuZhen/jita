//! 仲裁者：租约状态机、epoch、副本 seq 与替补决策。
//!
//! 这里只放纯逻辑，不依赖任何运行时。单机时将来编进本机节点做本地仲裁，
//! 多机时编译到 wasm32 跑在 Cloudflare Durable Object 里。
//! DO 的持久化、HTTP 路由和 alarm 在同 crate 的 `cloud` 模块（仅 wasm32）。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type Epoch = u64;
pub type Seq = u64;

/// driver 建议续约间隔（小于 TTL/2，允许丢一次续约）。
pub const HEARTBEAT_MS: u64 = 8_000;
/// 未初始化租约的占位持有人，不代表真实节点。
pub const BOOTSTRAP_HOLDER: &str = "bootstrap";
/// 租约有效期。
pub const LEASE_TTL_MS: u64 = 20_000;
/// 给 DO 重启 / 冷启动留出的宽限。
pub const DO_RESTART_GRACE_MS: u64 = 5_000;
/// 热备上报副本 seq 的最短间隔（仅提示，不参与仲裁）。
pub const STANDBY_REPORT_MIN_MS: u64 = 30_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeaseState {
    pub session_id: String,
    pub holder_node: String,
    pub epoch: Epoch,
    /// 各节点上报的副本 seq；替补时从这里挑「副本最新者」。
    #[serde(default)]
    pub replica_seq: BTreeMap<String, Seq>,
    pub last_renewal_ms: u64,
    /// 会话是否正在运行。driver 正常释放后为 false，空闲会话不做自动替补。
    #[serde(default = "lease_active_default")]
    pub active: bool,
}

fn lease_active_default() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handover {
    pub session_id: String,
    pub from: String,
    pub to: String,
    pub old_epoch: Epoch,
    pub new_epoch: Epoch,
    pub from_seq: Seq,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkDecision {
    pub fork_from_seq: Seq,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseError(pub String);

impl LeaseError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

impl std::fmt::Display for LeaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LeaseError {}

pub type LeaseResult<T> = std::result::Result<T, LeaseError>;

/// 单会话的租约仲裁器（对应一个 SessionDO / 一个本地仲裁实例）。
#[derive(Clone, Debug)]
pub struct LeaseArbiter {
    state: LeaseState,
}

impl LeaseArbiter {
    pub fn new(session_id: &str, holder: &str, epoch: Epoch, now_ms: u64) -> Self {
        let mut replica_seq = BTreeMap::new();
        if !holder.is_empty() {
            replica_seq.insert(holder.to_owned(), 0);
        }
        Self {
            state: LeaseState {
                session_id: session_id.to_owned(),
                holder_node: holder.to_owned(),
                epoch,
                replica_seq,
                last_renewal_ms: now_ms,
                active: true,
            },
        }
    }

    /// 从持久化状态重建（DO 内存不缓存状态，每次请求读回来）。
    pub fn from_state(state: LeaseState) -> Self {
        Self { state }
    }

    pub fn state(&self) -> &LeaseState {
        &self.state
    }

    pub fn epoch(&self) -> Epoch {
        self.state.epoch
    }

    pub fn holder(&self) -> &str {
        &self.state.holder_node
    }

    pub fn active(&self) -> bool {
        self.state.active
    }

    /// 首个 driver / 空闲会话接手：`bootstrap` 或已释放的租约。
    /// 若当前有活跃 driver，则等同于一次续约。返回的 `bool` 表示是否换了持有人。
    pub fn claim(&mut self, node: &str, epoch: Epoch, now_ms: u64) -> LeaseResult<bool> {
        if node.trim().is_empty() || node == BOOTSTRAP_HOLDER {
            return Err(LeaseError::new("节点名不能为空或为 bootstrap"));
        }

        // 首个 driver 接管未初始化的 DO。
        if self.state.holder_node == BOOTSTRAP_HOLDER {
            if epoch > self.state.epoch {
                self.state.epoch = epoch;
            }
            self.state.holder_node = node.to_owned();
            // bootstrap 只是占位持有人，不能留着被当成热备候选。
            self.state.replica_seq.remove(BOOTSTRAP_HOLDER);
            self.state.replica_seq.entry(node.to_owned()).or_insert(0);
            self.state.active = true;
            self.state.last_renewal_ms = now_ms;
            return Ok(true);
        }

        // driver 已正常释放：空闲会话由下一个开始回合的节点接手。
        if !self.state.active {
            let switched = node != self.state.holder_node;
            if switched {
                self.state.epoch += 1;
                self.state.holder_node = node.to_owned();
                self.state.replica_seq.entry(node.to_owned()).or_insert(0);
            } else if epoch > self.state.epoch {
                return Err(LeaseError::new(format!(
                    "续约被拒：epoch {epoch} 大于当前 {}",
                    self.state.epoch
                )));
            }
            self.state.active = true;
            self.state.last_renewal_ms = now_ms;
            return Ok(switched);
        }

        self.renew(node, epoch, now_ms)?;
        Ok(false)
    }

    pub fn renew(&mut self, node: &str, epoch: Epoch, now_ms: u64) -> LeaseResult<()> {
        if !self.state.active {
            return Err(LeaseError::new("会话空闲（已释放），需先 claim"));
        }
        if node != self.state.holder_node {
            return Err(LeaseError::new(format!(
                "续约被拒：{node} 不是 holder（{}）",
                self.state.holder_node
            )));
        }
        if epoch != self.state.epoch {
            return Err(LeaseError::new(format!(
                "续约被拒：epoch {epoch} 已失效（当前 {}）",
                self.state.epoch
            )));
        }
        self.state.last_renewal_ms = now_ms;
        Ok(())
    }

    /// driver 回合正常结束：保留持有人与 epoch，标记空闲。
    pub fn release(&mut self, node: &str, epoch: Epoch) -> LeaseResult<()> {
        if epoch != self.state.epoch || node != self.state.holder_node {
            return Err(LeaseError::new(format!(
                "释放被拒：{node}@{epoch} 不是当前持有人（{}@{}）",
                self.state.holder_node, self.state.epoch
            )));
        }
        self.state.active = false;
        Ok(())
    }

    pub fn report_replica(&mut self, node: &str, seq: Seq) {
        self.state.replica_seq.insert(node.to_owned(), seq);
    }

    pub fn expired(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.state.last_renewal_ms) >= LEASE_TTL_MS + DO_RESTART_GRACE_MS
    }

    /// 当前写者（epoch）能否继续接受写入。
    pub fn accepts(&self, epoch: Epoch) -> bool {
        self.state.active && epoch == self.state.epoch
    }

    /// 唯一的原子步骤：epoch 加 1、换持有人。必须由得到新租约的节点再次续约才能写。
    pub fn handover(&mut self, now_ms: u64) -> LeaseResult<Handover> {
        if !self.state.active {
            return Err(LeaseError::new("会话空闲（driver 已释放租约），不做替补"));
        }
        if !self.expired(now_ms) {
            return Err(LeaseError::new("租约未过期，不能替补"));
        }

        let current = self.state.holder_node.clone();
        let (to, from_seq) = self
            .state
            .replica_seq
            .iter()
            .filter(|(node, _)| {
                node.as_str() != current.as_str() && node.as_str() != BOOTSTRAP_HOLDER
            })
            .map(|(node, seq)| (node.clone(), *seq))
            .max_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)))
            .ok_or_else(|| LeaseError::new("没有在线热备可以接管"))?;

        let old_epoch = self.state.epoch;
        let handover = Handover {
            session_id: self.state.session_id.clone(),
            from: current.clone(),
            to: to.clone(),
            old_epoch,
            new_epoch: old_epoch + 1,
            from_seq,
        };
        // 旧 holder 不再持有租约：它要重新以热备身份上报，才能再次成为候选，
        // 避免过期的旧条目把已经掉线的旧 driver 又选回来。
        self.state.replica_seq.remove(&current);
        self.state.epoch = old_epoch + 1;
        self.state.holder_node = to;
        self.state.last_renewal_ms = now_ms;
        Ok(handover)
    }

    /// 旧 driver 回来时：它的本地未推送记录要拆成分叉，不能继续写。
    pub fn stale_driver_returns(
        &self,
        epoch: Epoch,
        last_local_seq: Seq,
    ) -> LeaseResult<ForkDecision> {
        if epoch >= self.state.epoch {
            return Err(LeaseError::new(format!(
                "epoch {epoch} 并非旧 epoch（当前 {}）",
                self.state.epoch
            )));
        }
        Ok(ForkDecision {
            fork_from_seq: last_local_seq,
            reason: format!(
                "旧 driver（epoch {epoch}）在当前写者 {}@{} 之后返回，本地未推送部分拆成分叉",
                self.state.holder_node, self.state.epoch
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPIRE_AT: u64 = LEASE_TTL_MS + DO_RESTART_GRACE_MS;

    fn arbiter() -> LeaseArbiter {
        LeaseArbiter::new("s1", BOOTSTRAP_HOLDER, 0, 1_000)
    }

    #[test]
    fn bootstrap_claim_becomes_first_holder_and_removes_bootstrap() {
        let mut arb = arbiter();
        assert!(arb.claim("a", 0, 2_000).unwrap());
        assert_eq!(arb.holder(), "a");
        assert_eq!(arb.epoch(), 0);
        assert!(arb.active());
        assert!(!arb.state().replica_seq.contains_key(BOOTSTRAP_HOLDER));
    }

    #[test]
    fn stale_epoch_renewal_is_rejected() {
        let mut arb = arbiter();
        arb.claim("a", 0, 2_000).unwrap();
        let err = arb.renew("a", 9, 3_000).unwrap_err();
        assert!(err.to_string().contains("已失效"));
        // 正确 epoch 的续约成功并刷新时间
        arb.renew("a", 0, 3_000).unwrap();
        assert_eq!(arb.state().last_renewal_ms, 3_000);
    }

    #[test]
    fn lease_expires_after_ttl_plus_grace() {
        let mut arb = arbiter();
        arb.claim("a", 0, 2_000).unwrap();
        assert!(!arb.expired(2_000 + EXPIRE_AT - 1));
        assert!(arb.expired(2_000 + EXPIRE_AT));
    }

    #[test]
    fn handover_picks_freshest_replica_and_bumps_epoch() {
        let mut arb = arbiter();
        arb.claim("a", 0, 2_000).unwrap();
        arb.report_replica("b", 7);
        arb.report_replica("c", 12);
        let h = arb.handover(2_000 + EXPIRE_AT).unwrap();
        assert_eq!(h.from, "a");
        assert_eq!(h.to, "c");
        assert_eq!(h.old_epoch, 0);
        assert_eq!(h.new_epoch, 1);
        assert_eq!(h.from_seq, 12);
        assert_eq!(arb.holder(), "c");
        assert_eq!(arb.epoch(), 1);
        // 旧写者被拒，新写者可以续约
        assert!(arb.renew("a", 0, 2_000 + EXPIRE_AT).is_err());
        arb.renew("c", 1, 2_000 + EXPIRE_AT).unwrap();
        assert!(!arb.accepts(0));
        assert!(arb.accepts(1));
    }

    #[test]
    fn old_holder_is_not_a_failover_candidate_after_handover() {
        let mut arb = arbiter();
        arb.claim("a", 0, 2_000).unwrap();
        arb.report_replica("b", 10);
        let h = arb.handover(2_000 + EXPIRE_AT).unwrap();
        assert_eq!(h.to, "b");
        assert_eq!(arb.state().replica_seq.get("a"), None);
        // b 也掉线，但 a 没有以热备身份重新上报，不能把 a 选回来
        let err = arb.handover(2_000 + EXPIRE_AT * 2).unwrap_err();
        assert!(err.to_string().contains("没有在线热备"));
    }

    #[test]
    fn no_standby_means_handover_fails_but_lease_stays_expired() {
        let mut arb = arbiter();
        arb.claim("a", 0, 2_000).unwrap();
        let err = arb.handover(2_000 + EXPIRE_AT).unwrap_err();
        assert!(err.to_string().contains("没有在线热备"));
        assert_eq!(arb.holder(), "a");
        assert_eq!(arb.epoch(), 0);
        assert!(arb.expired(2_000 + EXPIRE_AT));
    }

    #[test]
    fn released_lease_can_be_claimed_by_any_node_and_bumps_epoch_on_switch() {
        let mut arb = arbiter();
        arb.claim("a", 0, 2_000).unwrap();
        arb.release("a", 0).unwrap();
        assert!(!arb.active());
        // 空闲会话不做自动替补
        assert!(arb.handover(2_000 + EXPIRE_AT).is_err());

        assert!(arb.claim("b", 0, 25_000).unwrap());
        assert_eq!(arb.holder(), "b");
        assert_eq!(arb.epoch(), 1);
        assert!(arb.active());
    }

    #[test]
    fn same_node_reclaims_released_lease_without_epoch_bump() {
        let mut arb = arbiter();
        arb.claim("a", 0, 2_000).unwrap();
        arb.release("a", 0).unwrap();
        assert!(!arb.claim("a", 0, 3_000).unwrap());
        assert_eq!(arb.epoch(), 0);
        assert!(arb.active());
    }

    #[test]
    fn state_round_trips_through_json() {
        let mut arb = arbiter();
        arb.claim("a", 0, 2_000).unwrap();
        arb.report_replica("b", 5);
        let json = serde_json::to_string(arb.state()).unwrap();
        let restored: LeaseState = serde_json::from_str(&json).unwrap();
        assert_eq!(&restored, arb.state());
        let rebuilt = LeaseArbiter::from_state(restored);
        assert_eq!(rebuilt.holder(), "a");
        assert_eq!(rebuilt.epoch(), 0);
        assert_eq!(rebuilt.state().replica_seq.get("b"), Some(&5));
    }

    #[test]
    fn stale_driver_returns_is_a_fork_not_a_write() {
        let mut arb = arbiter();
        arb.claim("a", 0, 2_000).unwrap();
        arb.report_replica("b", 4);
        arb.handover(2_000 + EXPIRE_AT).unwrap();
        let fork = arb.stale_driver_returns(0, 4).unwrap();
        assert_eq!(fork.fork_from_seq, 4);
        assert!(fork.reason.contains("旧 driver"));
        assert!(arb.stale_driver_returns(1, 4).is_err());
    }
}
