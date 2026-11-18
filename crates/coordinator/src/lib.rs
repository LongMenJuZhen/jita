//! coordinator：租约仲裁（SessionDO）与池名册/凭据（PoolDO）。
//!
//! 文档 01/02：SessionDO 存租约、epoch、各节点副本 seq；PoolDO 存节点名册、
//! 证书公钥和配对请求。生产环境跑在 Cloudflare Durable Object 里，这里实现
//! 同样的语义并用可注入时钟做故障注入，接 DO 时只替换存储层。
//!
//! 文档 04：凭据只在节点之间点对点同步，coordinator 全程接触不到明文 DEK；
//! 新机器必须由客户端批准才能入池。
//!
//! 参数取自文档 02：心跳 5s、租约 TTL 20s、driver 自我隔离 15s。

use anyhow::{Context, Result, bail};
use harness_protocol::{Epoch, Seq};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const HEARTBEAT_MS: u64 = 5_000;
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

/// 单会话的租约仲裁器（对应一个 SessionDO）。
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
            },
            grace_ms: DO_RESTART_GRACE_MS,
        }
    }

    pub fn state(&self) -> &LeaseState {
        &self.state
    }

    /// 从 Durable Object 持久化的状态重建仲裁器（DO 内存不缓存状态，
    /// 每次请求都从 SQLite/KV 读回来，符合文档 01 的「只存谁能写」）。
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

    /// 心跳续约：只有当前 holder 且 epoch 匹配才允许。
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

    /// 只接受当前 epoch 的写入/批次（热备拒收旧 driver 的数据）。
    pub fn accepts(&self, epoch: Epoch) -> bool {
        epoch == self.state.epoch
    }

    /// **唯一的原子步骤**：epoch 加 1、换持有人、记录交接事件。
    pub fn handover(&mut self, now_ms: u64) -> Result<Handover> {
        if !self.expired(now_ms) {
            bail!("租约未过期，不能替补");
        }
        let candidates: Vec<(String, Seq)> = self
            .state
            .replica_seq
            .iter()
            .filter(|(node, _)| node.as_str() != self.state.holder_node)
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
        // 事务：以下三行一起生效，提交前对外什么都不变
        self.state.epoch += 1;
        self.state.holder_node = to;
        self.state.last_renewal_ms = now_ms;
        Ok(handover)
    }

    /// 旧 driver 回来：续约被拒，它没推出去的提交保留为分叉会话。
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
    /// 6 位配对码，客户端核对后才批准
    pub code: String,
    /// ed25519 / X25519 公钥指纹
    pub fingerprint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeRecord {
    pub name: String,
    pub fingerprint: String,
    pub approved: bool,
    /// 当前可用的 DEK 版本号；未批准或已吊销的节点为 None
    pub dek_version: Option<u64>,
    /// 该节点解密过的凭据与登录过的站点（吊销时提醒上游换掉）
    pub used_secrets: Vec<String>,
    pub logged_in_sites: Vec<String>,
}

/// 整个池一个 PoolDO：节点名册、证书公钥、配对请求、DEK 版本。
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

    /// `harnessd join` 显示 6 位配对码与公钥指纹，等待客户端批准。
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

    /// 客户端核对配对码与指纹后批准：签发节点证书并让在线成员用新节点公钥
    /// 重新包装 DEK（这里只记录版本号；明文 DEK 不上 coordinator）。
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

    /// 取某节点可用的 DEK 版本；未批准节点拿不到密钥。
    pub fn dek_for(&self, node: &str) -> Result<u64> {
        let rec = self.nodes.get(node).context("节点不在名册")?;
        if !rec.approved {
            bail!("未批准节点拿不到 DEK：{node}");
        }
        rec.dek_version.context("节点没有可用的 DEK")
    }

    /// 移除节点：吊销证书，生成新 DEK，只为剩下的节点重新包装。
    /// 返回该节点已经接触过的凭据/站点，提醒去上游换掉。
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
    fn handover_before_expiry_is_refused() {
        let mut a = arbiter();
        assert!(a.handover(1_000).is_err());
        assert_eq!(a.epoch(), 3);
    }

    #[test]
    fn stale_driver_commits_become_a_fork() {
        let mut a = arbiter();
        a.handover(LEASE_TTL_MS + DO_RESTART_GRACE_MS).unwrap();
        assert!(a.renew("mac-vm", 3, 30_000).is_err());
        let f = a.stale_driver_returns(3, 45).unwrap();
        assert_eq!(f.fork_from_seq, 45);
        assert!(f.reason.contains("分叉"));
    }

    #[test]
    fn unapproved_node_cannot_get_dek() {
        let mut p = PoolRegistry::new();
        let code = p.request_join("new-box", "fp-new");
        assert!(p.dek_for("new-box").is_err(), "未批准节点拿不到密钥");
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
        assert!(exposed.iter().any(|s| s.contains("GITHUB_TOKEN")));
        assert!(p.dek_for("nas").is_err(), "吊销后旧节点不在名册");
        assert_eq!(p.dek_for("pc").unwrap(), 2, "剩余节点换成新 DEK");
        assert_eq!(p.approved_nodes(), BTreeSet::from(["pc".to_owned()]));
    }
}
