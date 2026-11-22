//! PoolDO 的业务逻辑（文档 13 阶段 2）：名册、SETUP_TOKEN 引导、配对、
//! 吊销、请求 nonce 去重。
//!
//! 这是**纯逻辑**：不依赖 Cloudflare 运行时，worker 的 `PoolDo` 只是
//! storage 读写 + 调用这里；本地模拟 coordinator 复用同一份实现；
//! 测试在 native 跑，不需要 WASM 或真实账号。

use anyhow::{Result, bail};
use jita_protocol::coordinator::{
    AUTH_TS_WINDOW_MS, NONCE_TTL_MS, PoolInitReply, PoolInitRequest, PoolNode, PoolNodesReply,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::PoolRegistry;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CoordinatorPool {
    pub registry: PoolRegistry,
    pub setup_done: bool,
    /// nonce → 收到时的服务端时钟（60 秒窗口内去重）
    pub nonces: BTreeMap<String, u64>,
    pub pool_id: String,
}

impl Default for CoordinatorPool {
    fn default() -> Self {
        Self::new()
    }
}

/// 同时挂起的入池申请上限。
const MAX_PENDING_JOINS: usize = 16;

impl CoordinatorPool {
    pub fn new() -> Self {
        Self {
            registry: PoolRegistry::new(),
            setup_done: false,
            nonces: BTreeMap::new(),
            pool_id: String::new(),
        }
    }

    /// 第一个节点用部署时生成的一次性 SETUP_TOKEN 登记公钥并创建池。
    /// token 由 Worker secret / 本地模拟器环境变量提供，**不落盘**。
    pub fn init(
        &mut self,
        expected_token: &str,
        req: &PoolInitRequest,
        at_ms: u64,
    ) -> Result<PoolInitReply> {
        if self.setup_done {
            bail!("池已初始化，SETUP_TOKEN 已作废");
        }
        if expected_token.is_empty() || req.setup_token != expected_token {
            bail!("SETUP_TOKEN 不匹配");
        }
        if req.node.trim().is_empty() || req.public_key.is_empty() {
            bail!("缺少节点名或公钥");
        }
        // 第一个节点直接进名册，不需要配对码
        let code = self.registry.request_join(&req.node, &req.public_key);
        self.registry.approve(&code)?;
        self.setup_done = true;
        self.pool_id = format!("pool-{:016x}", pool_fingerprint(&req.node, at_ms));
        Ok(PoolInitReply {
            ok: true,
            pool_id: self.pool_id.clone(),
            error: None,
        })
    }

    /// 后续节点申请入池：生成配对码，等老节点在客户端批准。
    pub fn join(&mut self, node: &str, public_key: &str) -> Result<String> {
        if !self.setup_done {
            bail!("池未初始化");
        }
        if self.registry.nodes.contains_key(node) {
            bail!("节点已在名册");
        }
        if public_key.is_empty() {
            bail!("缺少公钥");
        }
        // join 是公开入口：限制待批准请求数，避免被刷满
        if self.registry.pending.len() >= MAX_PENDING_JOINS
            && !self.registry.pending.contains_key(node)
        {
            bail!("待批准的入池请求过多，请先处理或稍后再试");
        }
        Ok(self.registry.request_join(node, public_key))
    }

    pub fn approve(&mut self, code: &str) -> Result<()> {
        self.registry.approve(code)?;
        Ok(())
    }

    pub fn revoke(&mut self, node: &str) -> Result<()> {
        self.registry.revoke(node)?;
        Ok(())
    }

    /// 入口鉴权：查名册公钥、拒时钟偏差、nonce 去重防重放。
    /// 返回名册里登记的公钥（调用方再用它验签，不用请求里自带的公钥）。
    pub fn verify_auth(
        &mut self,
        node: &str,
        nonce: &str,
        ts: u64,
        now_ms: u64,
    ) -> Result<String> {
        // 顺手清理过期 nonce，避免存储无限增长
        self.nonces
            .retain(|_, seen| now_ms.saturating_sub(*seen) <= NONCE_TTL_MS);
        if ts.abs_diff(now_ms) > AUTH_TS_WINDOW_MS {
            bail!("请求已过期或时钟偏差过大");
        }
        let rec = self
            .registry
            .nodes
            .get(node)
            .filter(|r| r.approved && !r.fingerprint.is_empty())
            .ok_or_else(|| anyhow::anyhow!("节点不在名册或尚未批准"))?;
        if self.nonces.contains_key(nonce) {
            bail!("nonce 重放");
        }
        self.nonces.insert(nonce.to_owned(), now_ms);
        Ok(rec.fingerprint.clone())
    }

    pub fn nodes(&self) -> PoolNodesReply {
        let mut nodes: Vec<PoolNode> = self
            .registry
            .nodes
            .values()
            .map(|r| PoolNode {
                name: r.name.clone(),
                public_key: r.fingerprint.clone(),
                approved: r.approved,
                dek_version: r.dek_version,
            })
            .collect();
        nodes.sort_by(|a, b| a.name.cmp(&b.name));
        PoolNodesReply {
            nodes,
            setup_done: self.setup_done,
        }
    }
}

fn pool_fingerprint(node: &str, at_ms: u64) -> u64 {
    // 只用于生成一个稳定的池标识；不做安全用途
    let mut h = 0xcbf29ce484222325u64;
    for b in node.as_bytes().iter().chain(at_ms.to_le_bytes().iter()) {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_request(token: &str) -> PoolInitRequest {
        PoolInitRequest {
            setup_token: token.into(),
            node: "pc".into(),
            public_key: "deadbeef".into(),
        }
    }

    #[test]
    fn setup_token_bootstraps_first_node_and_is_one_shot() {
        let mut p = CoordinatorPool::new();
        assert!(p.init("wrong", &init_request("secret"), 100).is_err());
        let reply = p.init("secret", &init_request("secret"), 100).unwrap();
        assert!(reply.ok && !reply.pool_id.is_empty());
        assert!(p.setup_done);
        assert_eq!(p.nodes().nodes.len(), 1);
        assert_eq!(p.nodes().nodes[0].public_key, "deadbeef");
        // token 用第二次被拒
        assert!(p.init("secret", &init_request("secret"), 200).is_err());
    }

    #[test]
    fn join_requires_approval_before_auth_and_revoke_removes_it() {
        let mut p = CoordinatorPool::new();
        p.init("secret", &init_request("secret"), 100).unwrap();
        let code = p.join("nas", "cafebabe").unwrap();
        assert_eq!(code.len(), 6);
        // 未批准：verify_auth 拿不到公钥
        assert!(p.verify_auth("nas", "n1", 200, 200).is_err());
        p.approve(&code).unwrap();
        assert_eq!(p.verify_auth("nas", "n1", 200, 200).unwrap(), "cafebabe");
        // 吊销后所有请求被拒
        p.revoke("nas").unwrap();
        assert!(p.verify_auth("nas", "n2", 300, 300).is_err());
    }

    #[test]
    fn replay_and_clock_skew_are_rejected() {
        let mut p = CoordinatorPool::new();
        p.init("secret", &init_request("secret"), 100).unwrap();
        assert_eq!(p.verify_auth("pc", "n1", 1_000, 1_000).unwrap(), "deadbeef");
        assert!(p.verify_auth("pc", "n1", 1_001, 1_001).is_err(), "nonce 重放");
        assert!(
            p.verify_auth("pc", "n2", 1_000, 1_000 + AUTH_TS_WINDOW_MS + 1).is_err(),
            "时钟偏差过大"
        );
        // 新的 nonce 仍可用
        assert_eq!(p.verify_auth("pc", "n3", 2_000, 2_000).unwrap(), "deadbeef");
    }

    #[test]
    fn pool_state_survives_serialization() {
        let mut p = CoordinatorPool::new();
        p.init("secret", &init_request("secret"), 100).unwrap();
        p.join("nas", "cafebabe").unwrap();
        let text = serde_json::to_string(&p).unwrap();
        let back: CoordinatorPool = serde_json::from_str(&text).unwrap();
        assert_eq!(back, p);
        assert!(back.setup_done);
    }
}
