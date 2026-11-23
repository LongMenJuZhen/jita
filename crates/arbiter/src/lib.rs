//! 仲裁者（arbiter）：租约状态机、epoch、名册。
//!
//! 文档 01/10：仲裁逻辑写在不依赖运行时的 crate 里 —— 单机时编进 harnessd
//! 作为「本地仲裁」（状态存本地 SQLite），多机时编译成 WASM 跑在 Cloudflare
//! coordinator 里。两者是**同一份代码**。
//!
//! - `LeaseArbiter`：多机的租约/替补（epoch、副本 seq、交接）。
//! - `PoolRegistry`：节点名册、配对批准、DEK 版本。
//! - `LocalArbiter`（native only）：单机本地仲裁 —— 租约永远归本机，
//!   epoch 只在 harnessd 重启时 +1，状态存本地 SQLite。
//!
//! 不依赖 tokio / iroh / worker / goose，保证可编译到 `wasm32-unknown-unknown`。

use anyhow::{Context, Result, bail};
use jita_protocol::{Epoch, Seq};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub mod coordinator_pool;

/// driver 续约间隔。放慢到 8 秒以节省 Cloudflare 免费额度；
/// 仍小于 TTL(20s) / 2，允许丢一次续约而不丢租约。
pub const HEARTBEAT_MS: u64 = 8_000;
/// 热备上报副本 seq 的最短间隔（只在 seq 变化时上报，不参与租约续期）。
pub const STANDBY_REPORT_MIN_MS: u64 = 30_000;
/// 未初始化租约的占位持有人名，不代表任何真实节点。
pub const BOOTSTRAP_HOLDER: &str = "bootstrap";
pub const LEASE_TTL_MS: u64 = 20_000;
pub const DRIVER_ISOLATION_MS: u64 = 15_000;
pub const DO_RESTART_GRACE_MS: u64 = 5_000;

// ---------------------------------------------------------------- SessionDO

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeaseState {
    pub session_id: String,
    pub holder_node: String,
    pub epoch: Epoch,
    /// 各节点上报的副本 seq；接管人选从这里挑「副本最新者」
    pub replica_seq: BTreeMap<String, Seq>,
    pub last_renewal_ms: u64,
    /// 会话是否正在运行。driver 回合结束时主动释放（`release`）置为 false：
    /// 空闲会话不做自动替补（否则 alarm 会让租约在节点间来回跳），
    /// 任何节点下次开始回合时直接接手（`claim`）。旧状态没有该字段时按运行中处理。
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

#[derive(Clone, Debug)]
pub struct ForkDecision {
    pub fork_from_seq: Seq,
    pub reason: String,
}

/// 单会话的租约仲裁器（对应一个 SessionDO / 一个本地仲裁实例）。
pub struct LeaseArbiter {
    state: LeaseState,
    grace_ms: u64,
}

impl LeaseArbiter {
    pub fn new(session_id: &str, holder: &str, epoch: Epoch, now_ms: u64) -> Self {
        let mut replica_seq = BTreeMap::new();
        replica_seq.insert(holder.to_owned(), 0);
        Self {
            state: LeaseState {
                session_id: session_id.to_owned(),
                holder_node: holder.to_owned(),
                epoch,
                replica_seq,
                last_renewal_ms: now_ms,
                active: true,
            },
            grace_ms: DO_RESTART_GRACE_MS,
        }
    }

    pub fn state(&self) -> &LeaseState {
        &self.state
    }

    /// 从持久化状态重建仲裁器（DO 内存不缓存状态，每次请求都读回来）。
    pub fn from_state(state: LeaseState) -> Self {
        Self {
            state,
            grace_ms: DO_RESTART_GRACE_MS,
        }
    }

    pub fn epoch(&self) -> Epoch {
        self.state.epoch
    }
    pub fn holder(&self) -> &str {
        &self.state.holder_node
    }

    /// 首个 driver 接管未初始化的 DO（holder 还是 `bootstrap`）。
    /// 之后的续约走 `renew`；避免「没有任何节点能成为 holder」的死锁。
    ///
    /// 会话空闲（driver 已 `release`）时，任何已入池节点都可以接手：同一节点
    /// 沿用 epoch，换节点则 epoch 加 1（与替补相同的「唯一原子步骤」）。
    /// 返回值是否换了持有人，供 coordinator 记录交接事件。
    pub fn claim(&mut self, node: &str, epoch: Epoch, now_ms: u64) -> Result<()> {
        if self.state.holder_node != BOOTSTRAP_HOLDER {
            if !self.state.active {
                if node != self.state.holder_node {
                    self.state.epoch += 1;
                    self.state.holder_node = node.to_owned();
                    self.state.replica_seq.entry(node.to_owned()).or_insert(0);
                } else if epoch > self.state.epoch {
                    bail!("续约被拒：epoch {epoch} 大于当前 {}", self.state.epoch);
                }
                self.state.active = true;
                self.state.last_renewal_ms = now_ms;
                return Ok(());
            }
            return self.renew(node, epoch, now_ms);
        }
        if epoch > self.state.epoch {
            bail!("首个 driver 不能声明比当前更高的 epoch：{epoch} > {}", self.state.epoch);
        }
        self.state.holder_node = node.to_owned();
        self.state.epoch = epoch;
        self.state.last_renewal_ms = now_ms;
        // `bootstrap` 只是占位持有人，不是真实节点：接管后必须移出副本表，
        // 否则租约过期时会被当成「热备」选中，epoch 在占位节点和真实节点间来回跳
        // （真实 Cloudflare 冒烟发现）。
        self.state.replica_seq.remove(BOOTSTRAP_HOLDER);
        self.state.replica_seq.insert(node.to_owned(), 0);
        self.state.active = true;
        Ok(())
    }

    /// driver 回合正常结束：保留持有人与 epoch，标记空闲。之后不做自动替补，
    /// 下一个开始回合的节点用 `claim` 接手。只有当前持有人、当前 epoch 能释放。
    pub fn release(&mut self, node: &str, epoch: Epoch) -> Result<()> {
        if epoch != self.state.epoch || node != self.state.holder_node {
            bail!(
                "释放被拒：{node}@{epoch} 不是当前持有人（{}@{}）",
                self.state.holder_node,
                self.state.epoch
            );
        }
        self.state.active = false;
        Ok(())
    }

    pub fn active(&self) -> bool {
        self.state.active
    }

    pub fn renew(&mut self, node: &str, epoch: Epoch, now_ms: u64) -> Result<()> {
        if epoch != self.state.epoch {
            bail!("续约被拒：epoch {} 已失效（当前 {}）", epoch, self.state.epoch);
        }
        if node != self.state.holder_node {
            bail!("续约被拒：{node} 不是 holder（{}）", self.state.holder_node);
        }
        self.state.last_renewal_ms = now_ms;
        Ok(())
    }

    pub fn report_replica(&mut self, node: &str, seq: Seq) {
        self.state.replica_seq.insert(node.to_owned(), seq);
    }

    pub fn expired(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.state.last_renewal_ms) >= LEASE_TTL_MS + self.grace_ms
    }

    pub fn accepts(&self, epoch: Epoch) -> bool {
        epoch == self.state.epoch
    }

    /// **唯一的原子步骤**：epoch 加 1、换持有人、记录交接事件。
    pub fn handover(&mut self, now_ms: u64) -> Result<Handover> {
        if !self.state.active {
            bail!("会话空闲（driver 已释放租约），不做替补");
        }
        if !self.expired(now_ms) {
            bail!("租约未过期，不能替补");
        }
        let candidates: Vec<(String, Seq)> = self
            .state
            .replica_seq
            .iter()
            .filter(|(node, _)| {
                node.as_str() != self.state.holder_node && node.as_str() != BOOTSTRAP_HOLDER
            })
            .map(|(node, seq)| (node.clone(), *seq))
            .collect();
        let (to, from_seq) = candidates
            .into_iter()
            .max_by_key(|(_, seq)| *seq)
            .context("没有在线热备可以接管")?;

        let handover = Handover {
            session_id: self.state.session_id.clone(),
            from: self.state.holder_node.clone(),
            to: to.clone(),
            old_epoch: self.state.epoch,
            new_epoch: self.state.epoch + 1,
            from_seq,
        };
        self.state.epoch += 1;
        self.state.holder_node = to;
        self.state.last_renewal_ms = now_ms;
        Ok(handover)
    }

    pub fn stale_driver_returns(&self, epoch: Epoch, last_local_seq: Seq) -> Result<ForkDecision> {
        if epoch >= self.state.epoch {
            bail!("epoch {} 并非旧 epoch（当前 {}）", epoch, self.state.epoch);
        }
        Ok(ForkDecision {
            fork_from_seq: last_local_seq,
            reason: format!(
                "旧 driver（epoch {epoch}）在 {} 接管后返回，本地未推送提交拆成分叉",
                self.state.holder_node
            ),
        })
    }
}

// ------------------------------------------------------------------- PoolDO

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairingRequest {
    pub node: String,
    pub code: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeRecord {
    pub name: String,
    pub fingerprint: String,
    pub approved: bool,
    pub dek_version: Option<u64>,
    pub used_secrets: Vec<String>,
    pub logged_in_sites: Vec<String>,
}

/// 整个池一个：节点名册、证书公钥、配对请求、DEK 版本。
/// 序列化是为了让 PoolDO 把名册持久化（文档 13 阶段 2）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PoolRegistry {
    pub nodes: BTreeMap<String, NodeRecord>,
    pub pending: BTreeMap<String, PairingRequest>,
    pub dek_version: u64,
    next_code: u64,
}

impl PoolRegistry {
    pub fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            pending: BTreeMap::new(),
            dek_version: 1,
            next_code: 313_337,
        }
    }

    pub fn request_join(&mut self, node: &str, fingerprint: &str) -> String {
        let code = format!("{:06}", self.next_code % 1_000_000);
        self.next_code += 1;
        self.pending.insert(
            node.to_owned(),
            PairingRequest {
                node: node.to_owned(),
                code: code.clone(),
                fingerprint: fingerprint.to_owned(),
            },
        );
        code
    }

    pub fn approve(&mut self, code: &str) -> Result<&NodeRecord> {
        let node = self
            .pending
            .iter()
            .find(|(_, r)| r.code == code)
            .map(|(n, _)| n.clone())
            .context("配对码不存在或已批准")?;
        let req = self.pending.remove(&node).context("配对请求丢失")?;
        self.nodes.insert(
            node.clone(),
            NodeRecord {
                name: node.clone(),
                fingerprint: req.fingerprint,
                approved: true,
                dek_version: Some(self.dek_version),
                used_secrets: Vec::new(),
                logged_in_sites: Vec::new(),
            },
        );
        Ok(self.nodes.get(&node).unwrap())
    }

    pub fn dek_for(&self, node: &str) -> Result<u64> {
        let rec = self.nodes.get(node).context("节点不在名册")?;
        if !rec.approved {
            bail!("未批准节点拿不到 DEK：{node}");
        }
        rec.dek_version.context("节点没有可用的 DEK")
    }

    pub fn revoke(&mut self, node: &str) -> Result<Vec<String>> {
        let removed = self.nodes.remove(node).context("节点不在名册")?;
        self.pending.remove(node);
        self.dek_version += 1;
        for rec in self.nodes.values_mut() {
            if rec.approved {
                rec.dek_version = Some(self.dek_version);
            }
        }
        let mut exposed: Vec<String> = removed
            .used_secrets
            .iter()
            .map(|s| format!("凭据 {s}"))
            .chain(
                removed
                    .logged_in_sites
                    .iter()
                    .map(|s| format!("站点 {s}")),
            )
            .collect();
        exposed.sort();
        Ok(exposed)
    }

    pub fn approved_nodes(&self) -> BTreeSet<String> {
        self.nodes
            .iter()
            .filter(|(_, r)| r.approved)
            .map(|(n, _)| n.clone())
            .collect()
    }
}

impl Default for PoolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------- 单机本地仲裁（native）

#[cfg(not(target_arch = "wasm32"))]
pub mod local {
    //! 单机内置仲裁：租约永远归本机，epoch 在 harnessd 重启时 +1，
    //! 状态存本地 SQLite（文档 01「部署形态」）。没有热备，不做替补。

    use super::*;
    use std::path::Path;

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct LocalLease {
        pub session_id: String,
        pub holder_node: String,
        pub epoch: Epoch,
    }

    /// 只读查看某会话当前持久化 epoch（不改状态，供验收读取）。
    pub fn peek_epoch(path: &Path, session_id: &str) -> Result<Epoch> {
        let conn = rusqlite::Connection::open(path)?;
        Ok(conn.query_row(
            "SELECT epoch FROM leases WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )?)
    }

    /// 单机仲裁者：本地 SQLite 里存每个会话的 epoch。
    pub struct LocalArbiter {
        conn: rusqlite::Connection,
        pub node: String,
    }

    impl LocalArbiter {
        /// 打开本地状态库；每次打开（即 harnessd 重启）把 epoch 加 1。
        pub fn open(path: &Path, node: &str) -> Result<Self> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let conn = rusqlite::Connection::open(path)?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS leases (
                     session_id TEXT PRIMARY KEY,
                     holder_node TEXT NOT NULL,
                     epoch INTEGER NOT NULL
                 )",
            )?;
            let mut arbiter = Self {
                conn,
                node: node.to_owned(),
            };
            arbiter.bump_all()?;
            Ok(arbiter)
        }

        fn bump_all(&mut self) -> Result<()> {
            let tx = self.conn.transaction()?;
            tx.execute(
                "UPDATE leases SET epoch = epoch + 1, holder_node = ?1",
                [&self.node],
            )?;
            tx.commit()?;
            Ok(())
        }

        /// 取（或创建）某会话的本地租约。单机时 holder 永远是本机。
        pub fn lease(&mut self, session_id: &str) -> Result<LocalLease> {
            self.conn.execute(
                "INSERT OR IGNORE INTO leases (session_id, holder_node, epoch) VALUES (?1, ?2, 0)",
                rusqlite::params![session_id, self.node],
            )?;
            // 新建的会话也带上本次启动的 epoch
            self.conn.execute(
                "UPDATE leases SET epoch = epoch + 1 WHERE session_id = ?1 AND epoch = 0",
                [session_id],
            )?;
            let epoch: Epoch = self.conn.query_row(
                "SELECT epoch FROM leases WHERE session_id = ?1",
                [session_id],
                |row| row.get(0),
            )?;
            Ok(LocalLease {
                session_id: session_id.to_owned(),
                holder_node: self.node.clone(),
                epoch,
            })
        }

        /// 退回单机时把 coordinator 的 epoch 导回本地仲裁（取较大值，
        /// 不允许 epoch 倒退；文档 13 第 7 节）。
        pub fn set_epoch_at_least(&mut self, session_id: &str, epoch: Epoch) -> Result<()> {
            self.conn.execute(
                "INSERT OR IGNORE INTO leases (session_id, holder_node, epoch) VALUES (?1, ?2, 0)",
                rusqlite::params![session_id, self.node],
            )?;
            self.conn.execute(
                "UPDATE leases SET epoch = ?2 WHERE session_id = ?1 AND epoch < ?2",
                rusqlite::params![session_id, epoch],
            )?;
            Ok(())
        }

        pub fn epoch(&self, session_id: &str) -> Result<Epoch> {
            Ok(self.conn.query_row(
                "SELECT epoch FROM leases WHERE session_id = ?1",
                [session_id],
                |row| row.get(0),
            )?)
        }

        pub fn is_single_node(&self) -> bool {
            true
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn epoch_increments_on_each_restart() {
            let dir = std::env::temp_dir().join(format!("jita-arbiter-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("arbiter.db");

            let mut first = LocalArbiter::open(&path, "laptop").unwrap();
            assert!(first.is_single_node());
            let l1 = first.lease("s1").unwrap();
            assert_eq!(l1.holder_node, "laptop");
            drop(first);

            let mut second = LocalArbiter::open(&path, "laptop").unwrap();
            let l2 = second.lease("s1").unwrap();
            assert_eq!(l2.epoch, l1.epoch + 1, "重启 epoch 应 +1");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arbiter() -> LeaseArbiter {
        let mut a = LeaseArbiter::new("s1", "mac-vm", 3, 0);
        a.report_replica("mac-vm", 42);
        a.report_replica("pc", 40);
        a.report_replica("nas", 38);
        a
    }

    #[test]
    fn stale_epoch_renewal_is_rejected() {
        let mut a = arbiter();
        assert!(a.renew("mac-vm", 3, 1_000).is_ok());
        assert!(a.renew("mac-vm", 2, 2_000).is_err());
        assert!(a.renew("pc", 3, 3_000).is_err());
    }

    #[test]
    fn lease_expires_after_ttl_plus_grace() {
        let a = arbiter();
        assert!(!a.expired(LEASE_TTL_MS + DO_RESTART_GRACE_MS - 1));
        assert!(a.expired(LEASE_TTL_MS + DO_RESTART_GRACE_MS));
    }

    #[test]
    fn handover_picks_freshest_replica_and_bumps_epoch() {
        let mut a = arbiter();
        let h = a.handover(LEASE_TTL_MS + DO_RESTART_GRACE_MS).unwrap();
        assert_eq!(h.to, "pc");
        assert_eq!(h.from_seq, 40);
        assert_eq!((h.old_epoch, h.new_epoch), (3, 4));
        assert!(a.accepts(4));
        assert!(!a.accepts(3));
    }

    #[test]
    fn bootstrap_placeholder_is_never_a_failover_candidate() {
        let mut a = LeaseArbiter::new("s", BOOTSTRAP_HOLDER, 0, 0);
        a.claim("pc", 0, 0).unwrap();
        assert!(!a.state().replica_seq.contains_key(BOOTSTRAP_HOLDER));
        // 只有 driver 自己、没有热备：过期后不能替补给占位节点
        let t = LEASE_TTL_MS + DO_RESTART_GRACE_MS;
        assert!(a.handover(t).is_err());
        assert_eq!(a.holder(), "pc");
        assert_eq!(a.epoch(), 0);
        // 有真实热备时才替补
        a.report_replica("nas", 5);
        let h = a.handover(t).unwrap();
        assert_eq!(h.to, "nas");
        assert_eq!(h.new_epoch, 1);
    }

    #[test]
    fn released_lease_is_not_failed_over_and_any_node_can_claim_it() {
        let mut a = arbiter();
        let t = LEASE_TTL_MS + DO_RESTART_GRACE_MS;
        // 非持有人、旧 epoch 都不能释放
        assert!(a.release("pc", 3).is_err());
        assert!(a.release("mac-vm", 2).is_err());
        a.release("mac-vm", 3).unwrap();
        assert!(!a.active());
        // 空闲会话过期也不替补，避免 alarm 让租约在节点间来回跳
        assert!(a.handover(t * 10).is_err());
        assert_eq!((a.holder(), a.epoch()), ("mac-vm", 3));
        // 另一台机器开始新回合：直接接手，epoch 加 1
        a.claim("pc", 3, t * 10).unwrap();
        assert_eq!((a.holder(), a.epoch()), ("pc", 4));
        assert!(a.active());
        // 接手后旧持有人续约被拒
        assert!(a.renew("mac-vm", 3, t * 10).is_err());
        // 运行中的会话不能被别人 claim
        assert!(a.claim("mac-vm", 4, t * 10).is_err());
    }

    #[test]
    fn same_node_reclaims_released_lease_without_epoch_bump() {
        let mut a = arbiter();
        a.release("mac-vm", 3).unwrap();
        a.claim("mac-vm", 3, 5).unwrap();
        assert_eq!((a.holder(), a.epoch()), ("mac-vm", 3));
        assert!(a.active());
    }

    #[test]
    fn unapproved_node_cannot_get_dek() {
        let mut p = PoolRegistry::new();
        let code = p.request_join("new-box", "fp-new");
        assert!(p.dek_for("new-box").is_err());
        p.approve(&code).unwrap();
        assert_eq!(p.dek_for("new-box").unwrap(), 1);
    }

    #[test]
    fn revoking_node_rotates_dek_and_reports_exposure() {
        let mut p = PoolRegistry::new();
        let c1 = p.request_join("pc", "fp-pc");
        let c2 = p.request_join("nas", "fp-nas");
        p.approve(&c1).unwrap();
        p.approve(&c2).unwrap();
        p.nodes.get_mut("nas").unwrap().used_secrets = vec!["GITHUB_TOKEN".into()];
        p.nodes.get_mut("nas").unwrap().logged_in_sites = vec!["github.com".into()];
        let exposed = p.revoke("nas").unwrap();
        assert_eq!(exposed.len(), 2);
        assert_eq!(p.dek_for("pc").unwrap(), 2);
    }
}

#[cfg(test)]
mod claim_tests {
    use super::*;

    #[test]
    fn bootstrap_lease_can_be_claimed_by_the_first_driver() {
        let mut a = LeaseArbiter::new("s1", "bootstrap", 0, 100);
        a.claim("pc", 0, 200).unwrap();
        assert_eq!(a.holder(), "pc");
        assert_eq!(a.state().replica_seq.get("pc"), Some(&0));
        // 之后就是正常续约语义
        a.renew("pc", 0, 300).unwrap();
        assert!(a.renew("nas", 0, 400).is_err());
        // 重复 claim 走 renew，不会重置 epoch
        a.claim("pc", 0, 500).unwrap();
        assert_eq!(a.epoch(), 0);
    }
}
