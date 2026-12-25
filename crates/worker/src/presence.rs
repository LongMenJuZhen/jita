//! 节点在线状态：池里的机器定期发心跳，超过阈值没心跳就算离线。
//!
//! 同样只放纯逻辑，不依赖 Cloudflare；`cloud.rs` 的 `PoolDO` 负责持久化与 HTTP。

use crate::lease::BOOTSTRAP_HOLDER;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 节点建议心跳间隔。
pub const NODE_HEARTBEAT_MS: u64 = 5_000;
/// 超过这个时间没有心跳就视为离线（5 秒心跳，允许丢 2 次）。
pub const NODE_OFFLINE_AFTER_MS: u64 = 15_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceError(pub String);

impl PresenceError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

impl std::fmt::Display for PresenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PresenceError {}

pub type PresenceResult<T> = std::result::Result<T, PresenceError>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodePresence {
    pub last_seen_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeView {
    pub name: String,
    pub last_seen_ms: u64,
    pub online: bool,
}

/// 一个池的节点在线状态（对应一个 PoolDO），同时就是持久化的状态结构。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PoolPresence {
    #[serde(default)]
    nodes: BTreeMap<String, NodePresence>,
}

impl PoolPresence {
    pub fn new() -> Self {
        Self::default()
    }

    /// 节点上报一次心跳；未知节点会被登记进来。
    pub fn heartbeat(&mut self, node: &str, now_ms: u64) -> PresenceResult<NodeView> {
        let name = node.trim();
        if name.is_empty() {
            return Err(PresenceError::new("节点名不能为空"));
        }
        if name == BOOTSTRAP_HOLDER {
            return Err(PresenceError::new("bootstrap 不是真实节点"));
        }
        self.nodes.insert(
            name.to_owned(),
            NodePresence {
                last_seen_ms: now_ms,
            },
        );
        Ok(NodeView {
            name: name.to_owned(),
            last_seen_ms: now_ms,
            online: true,
        })
    }

    /// 全部节点及其在线状态（按名字排序）。
    pub fn nodes(&self, now_ms: u64) -> Vec<NodeView> {
        self.nodes
            .iter()
            .map(|(name, presence)| NodeView {
                name: name.clone(),
                last_seen_ms: presence.last_seen_ms,
                online: is_online(presence.last_seen_ms, now_ms),
            })
            .collect()
    }

    pub fn online_nodes(&self, now_ms: u64) -> Vec<String> {
        self.nodes(now_ms)
            .into_iter()
            .filter(|view| view.online)
            .map(|view| view.name)
            .collect()
    }

    pub fn is_online(&self, node: &str, now_ms: u64) -> bool {
        self.nodes
            .get(node)
            .is_some_and(|presence| is_online(presence.last_seen_ms, now_ms))
    }
}

pub fn is_online(last_seen_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(last_seen_ms) < NODE_OFFLINE_AFTER_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heartbeat_registers_node_and_marks_online() {
        let mut pool = PoolPresence::new();
        let view = pool.heartbeat("a", 1_000).unwrap();
        assert_eq!(view.name, "a");
        assert!(view.online);
        assert!(pool.is_online("a", 1_000));
        assert_eq!(pool.online_nodes(1_000), vec!["a"]);
    }

    #[test]
    fn node_goes_offline_after_missing_heartbeats() {
        let mut pool = PoolPresence::new();
        pool.heartbeat("a", 1_000).unwrap();
        assert!(pool.is_online("a", 1_000 + NODE_OFFLINE_AFTER_MS - 1));
        assert!(!pool.is_online("a", 1_000 + NODE_OFFLINE_AFTER_MS));
        assert!(pool.online_nodes(1_000 + NODE_OFFLINE_AFTER_MS).is_empty());
    }

    #[test]
    fn heartbeat_refreshes_last_seen() {
        let mut pool = PoolPresence::new();
        pool.heartbeat("a", 1_000).unwrap();
        pool.heartbeat("a", 10_000).unwrap();
        assert!(pool.is_online("a", 20_000));
        assert!(!pool.is_online("a", 25_000));
    }

    #[test]
    fn nodes_are_sorted_and_unknown_is_offline() {
        let mut pool = PoolPresence::new();
        pool.heartbeat("b", 1_000).unwrap();
        pool.heartbeat("a", 1_000).unwrap();
        let views = pool.nodes(2_000);
        assert_eq!(
            views.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert!(views.iter().all(|v| v.online));
        assert!(!pool.is_online("missing", 2_000));
    }

    #[test]
    fn rejects_empty_node_name_and_bootstrap() {
        let mut pool = PoolPresence::new();
        assert!(pool.heartbeat("  ", 1_000).is_err());
        assert!(pool.heartbeat(BOOTSTRAP_HOLDER, 1_000).is_err());
        assert!(pool.nodes(1_000).is_empty());
    }

    #[test]
    fn state_round_trips_through_json() {
        let mut pool = PoolPresence::new();
        pool.heartbeat("a", 1_000).unwrap();
        let json = serde_json::to_string(&pool).unwrap();
        let restored: PoolPresence = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, pool);
        assert!(restored.is_online("a", 2_000));
    }

    #[test]
    fn durations_are_sane() {
        // 心跳间隔必须小于离线阈值，否则会一直闪断
        assert!(NODE_HEARTBEAT_MS < NODE_OFFLINE_AFTER_MS);
    }
}
