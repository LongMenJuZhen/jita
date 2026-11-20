//! 节点与 coordinator 之间的契约（文档 13）。
//!
//! 路由解析做成纯函数放在这里：worker 编到 WASM，DO 逻辑没法在 native 跑，
//! 所以「动作与 session id 分开」这件事由协议层定义、测试也在协议层跑。
//! worker、本地模拟 coordinator、节点客户端三方共用同一份解析与类型。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::{Epoch, Seq};

pub const HEALTH_PATH: &str = "/health";
pub const SESSION_PREFIX: &str = "/s/";
pub const POOL_PREFIX: &str = "/pool/";

/// 会话级动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAction {
    Renew,
    Report,
    Handover,
    Status,
}

impl SessionAction {
    pub fn as_path(self) -> &'static str {
        match self {
            Self::Renew => "renew",
            Self::Report => "report",
            Self::Handover => "handover",
            Self::Status => "status",
        }
    }

    fn from_segment(s: &str) -> Option<Self> {
        match s {
            "renew" => Some(Self::Renew),
            "report" => Some(Self::Report),
            "handover" => Some(Self::Handover),
            "status" => Some(Self::Status),
            _ => None,
        }
    }
}

/// 池级动作（名册、配对、初始化、吊销；阶段 2 起由 PoolDO 处理）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolAction {
    Health,
    Init,
    Join,
    Approve,
    Revoke,
    Nodes,
}

impl PoolAction {
    pub fn as_path(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Init => "init",
            Self::Join => "join",
            Self::Approve => "approve",
            Self::Revoke => "revoke",
            Self::Nodes => "nodes",
        }
    }

    fn from_segment(s: &str) -> Option<Self> {
        match s {
            "health" => Some(Self::Health),
            "init" => Some(Self::Init),
            "join" => Some(Self::Join),
            "approve" => Some(Self::Approve),
            "revoke" => Some(Self::Revoke),
            "nodes" => Some(Self::Nodes),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoordinatorPath {
    Health,
    Session { id: String, action: SessionAction },
    Pool { action: PoolAction },
}

/// 解析 coordinator 路径。无法识别返回 None（入口回 404）。
pub fn parse_path(path: &str) -> Option<CoordinatorPath> {
    let path = path.split('?').next().unwrap_or(path);
    if path == HEALTH_PATH {
        return Some(CoordinatorPath::Health);
    }
    if let Some(rest) = path.strip_prefix(SESSION_PREFIX) {
        let mut parts = rest.split('/');
        let id = parts.next().unwrap_or_default();
        if id.is_empty() {
            return None;
        }
        let action = match parts.next() {
            None => SessionAction::Status,
            Some(seg) => SessionAction::from_segment(seg)?,
        };
        // 多出来的路径段是拼错的请求，拒掉而不是静默忽略
        if parts.next().is_some() {
            return None;
        }
        return Some(CoordinatorPath::Session {
            id: id.to_owned(),
            action,
        });
    }
    if let Some(rest) = path.strip_prefix(POOL_PREFIX) {
        let action = PoolAction::from_segment(rest.split('/').next().unwrap_or_default())?;
        return Some(CoordinatorPath::Pool { action });
    }
    None
}

/// 构造会话动作路径（`GET /s/{id}` 表示 Status）。
pub fn session_path(id: &str, action: SessionAction) -> String {
    format!("{SESSION_PREFIX}{id}/{}", action.as_path())
}

/// 旧入口的行为：把去掉首斜杠的**整条路径**当 session id。
/// 保留这个函数是为了在测试里证明旧实现确实把动作吞进了 id，
/// 导致 DO 里按 `/renew` 匹配的分支永远到不了。
pub fn legacy_session_id(path: &str) -> &str {
    path.trim_start_matches('/')
}

// ---------------------------------------------------------------- 请求 / 响应

/// 续约：不再带 `now_ms`，租约时间一律用 coordinator 服务端时钟（文档 13 第 6 节）。
/// `deny_unknown_fields` 让带调用方时钟的旧请求直接被拒，而不是被静默忽略。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RenewRequest {
    pub node: String,
    pub epoch: Epoch,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReportRequest {
    pub node: String,
    pub seq: Seq,
}

/// 手动触发交接（验收用）；生产里由 DO alarm 驱动。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HandoverRequest {}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RenewReply {
    pub ok: bool,
    pub epoch: Epoch,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusReply {
    pub session_id: String,
    pub holder: String,
    pub epoch: Epoch,
    pub replica_seq: BTreeMap<String, Seq>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthReply {
    pub ok: bool,
    pub service: &'static str,
    pub clock_ms: u64,
}

impl HealthReply {
    pub fn new(clock_ms: u64) -> Self {
        Self {
            ok: true,
            service: "jita-coordinator",
            clock_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_entry_swallows_the_action_into_the_session_id() {
        // 阶段 1 的证据：旧入口把 /s/s1/renew 整条路径当 session id，
        // 转发给 DO 的请求路径仍是 /s/s1/renew，永远匹配不上 "/renew"。
        let path = "/s/s1/renew";
        assert_eq!(legacy_session_id(path), "s/s1/renew");
        assert_ne!(legacy_session_id(path).split('/').next(), Some("s1"));
        // 旧实现下 DO 的路径仍是原路径，不等于它自己匹配的 "/renew"
        assert_ne!(path, "/renew");
    }

    #[test]
    fn new_router_separates_session_id_and_action() {
        assert_eq!(parse_path(HEALTH_PATH), Some(CoordinatorPath::Health));
        assert_eq!(
            parse_path("/s/s1/renew"),
            Some(CoordinatorPath::Session {
                id: "s1".into(),
                action: SessionAction::Renew,
            })
        );
        assert_eq!(
            parse_path("/s/s1"),
            Some(CoordinatorPath::Session {
                id: "s1".into(),
                action: SessionAction::Status,
            })
        );
        assert_eq!(
            parse_path("/s/s1/status"),
            Some(CoordinatorPath::Session {
                id: "s1".into(),
                action: SessionAction::Status,
            })
        );
        assert_eq!(
            parse_path(session_path("s1", SessionAction::Report).as_str()),
            Some(CoordinatorPath::Session {
                id: "s1".into(),
                action: SessionAction::Report,
            })
        );
        assert_eq!(
            parse_path("/pool/nodes"),
            Some(CoordinatorPath::Pool {
                action: PoolAction::Nodes,
            })
        );
        assert_eq!(parse_path("/s//renew"), None);
        assert_eq!(parse_path("/s/s1/renew/extra"), None);
        assert_eq!(parse_path("/whatever"), None);
    }

    #[test]
    fn renew_request_rejects_a_caller_clock() {
        let r: RenewRequest = serde_json::from_str(r#"{"node":"pc","epoch":3}"#).unwrap();
        assert_eq!(r.node, "pc");
        assert_eq!(r.epoch, 3);
        // 旧协议里带 now_ms：新契约必须拒收，否则调用方时钟又悄悄回来了
        assert!(
            serde_json::from_str::<RenewRequest>(r#"{"node":"pc","epoch":3,"now_ms":123}"#)
                .is_err()
        );
    }
}
