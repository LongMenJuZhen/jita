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
    /// driver 回合正常结束，释放租约（会话变为空闲，不做自动替补）
    Release,
}

impl SessionAction {
    pub fn as_path(self) -> &'static str {
        match self {
            Self::Renew => "renew",
            Self::Report => "report",
            Self::Handover => "handover",
            Self::Status => "status",
            Self::Release => "release",
        }
    }

    fn from_segment(s: &str) -> Option<Self> {
        match s {
            "renew" => Some(Self::Renew),
            "report" => Some(Self::Report),
            "handover" => Some(Self::Handover),
            "status" => Some(Self::Status),
            "release" => Some(Self::Release),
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
    /// 入口鉴权时向 PoolDO 查公钥 / 做 nonce 去重（内部接口）
    VerifyAuth,
}

impl PoolAction {
    /// 只给 Worker 入口内部调用，外部请求一律 404（否则任何人都能烧 nonce、探测名册）。
    pub fn is_internal(self) -> bool {
        matches!(self, Self::VerifyAuth)
    }

    /// 必须带名册内已批准节点的签名：批准入池、吊销、读名册。
    /// 公开的只有 health / init（SETUP_TOKEN 一次性保护）/ join（新节点还没有身份）。
    pub fn requires_auth(self) -> bool {
        matches!(self, Self::Approve | Self::Revoke | Self::Nodes)
    }

    pub fn as_path(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Init => "init",
            Self::Join => "join",
            Self::Approve => "approve",
            Self::Revoke => "revoke",
            Self::Nodes => "nodes",
            Self::VerifyAuth => "verify-auth",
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
            "verify-auth" => Some(Self::VerifyAuth),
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
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct RenewRequest {
    pub node: String,
    pub epoch: Epoch,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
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
    /// 会话是否正在运行；旧 coordinator 不返回该字段时按运行中处理
    #[serde(default = "status_active_default")]
    pub active: bool,
}

fn status_active_default() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthReply {
    pub ok: bool,
    pub service: String,
    pub clock_ms: u64,
}

impl HealthReply {
    pub fn new(clock_ms: u64) -> Self {
        Self {
            ok: true,
            service: "jita-coordinator".into(),
            clock_ms,
        }
    }
}

// ---------------------------------------------------------------- 应用层签名

/// 鉴权头：值是 `Auth` 的 JSON。签名覆盖 method + path + ts + nonce；
/// 请求体完整性由 TLS 保证（worker 不必读完 body 才能转发，见文档 13 第 11 节）。
pub const AUTH_HEADER: &str = "x-jita-auth";
/// ts 与服务端时钟允许的最大偏差
pub const AUTH_TS_WINDOW_MS: u64 = 60_000;
/// nonce 去重窗口（与 ts 窗口一致）
pub const NONCE_TTL_MS: u64 = 60_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Auth {
    pub node: String,
    /// Unix 毫秒
    pub ts: u64,
    pub nonce: String,
    /// ed25519 签名（hex）
    pub sig: String,
}

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("请求已过期或时钟偏差过大（ts={ts}，服务端={now}）")]
    ClockSkew { ts: u64, now: u64 },
    #[error("公钥格式错误")]
    BadPublicKey,
    #[error("签名格式错误")]
    BadSignature,
    #[error("签名校验失败")]
    VerificationFailed,
}

/// 待签字节串：带版本前缀，避免签名被挪用到别的协议。
pub fn signing_payload(method: &str, path: &str, ts: u64, nonce: &str) -> Vec<u8> {
    format!("jita-coordinator-v1\n{method}\n{path}\n{ts}\n{nonce}").into_bytes()
}

pub fn sign_auth(
    secret_key: &[u8; 32],
    node: &str,
    method: &str,
    path: &str,
    ts: u64,
    nonce: &str,
) -> Auth {
    use ed25519_dalek::{Signer, SigningKey};
    let sk = SigningKey::from_bytes(secret_key);
    let sig = sk.sign(&signing_payload(method, path, ts, nonce));
    Auth {
        node: node.to_owned(),
        ts,
        nonce: nonce.to_owned(),
        sig: hex_encode(&sig.to_bytes()),
    }
}

/// 用节点已有的 ed25519 身份签名（私钥不出 `NodeIdentity`）。
pub fn auth_signed(
    node: &str,
    method: &str,
    path: &str,
    ts: u64,
    nonce: &str,
    sign: impl FnOnce(&[u8]) -> [u8; 64],
) -> Auth {
    let sig = sign(&signing_payload(method, path, ts, nonce));
    Auth {
        node: node.to_owned(),
        ts,
        nonce: nonce.to_owned(),
        sig: hex_encode(&sig),
    }
}

pub fn public_key_hex(secret_key: &[u8; 32]) -> String {
    use ed25519_dalek::SigningKey;
    hex_encode(&SigningKey::from_bytes(secret_key).verifying_key().to_bytes())
}

/// 校验：先查时钟窗口，再用名册里的公钥验签。nonce 去重在 PoolDO 做。
pub fn verify_auth(
    auth: &Auth,
    method: &str,
    path: &str,
    now_ms: u64,
    public_key_hex: &str,
) -> Result<(), AuthError> {
    if auth.ts.abs_diff(now_ms) > AUTH_TS_WINDOW_MS {
        return Err(AuthError::ClockSkew {
            ts: auth.ts,
            now: now_ms,
        });
    }
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let pk = hex_decode(public_key_hex).ok_or(AuthError::BadPublicKey)?;
    let pk: [u8; 32] = pk.try_into().map_err(|_| AuthError::BadPublicKey)?;
    let vk = VerifyingKey::from_bytes(&pk).map_err(|_| AuthError::BadPublicKey)?;
    let sig_bytes = hex_decode(&auth.sig).ok_or(AuthError::BadSignature)?;
    let sig = Signature::from_slice(&sig_bytes).map_err(|_| AuthError::BadSignature)?;
    vk.verify(&signing_payload(method, path, auth.ts, &auth.nonce), &sig)
        .map_err(|_| AuthError::VerificationFailed)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    for i in (0..b.len()).step_by(2) {
        let hi = (b[i] as char).to_digit(16)?;
        let lo = (b[i + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

// ---------------------------------------------------------------- PoolDO 契约

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct PoolInitRequest {
    pub setup_token: String,
    pub node: String,
    pub public_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PoolInitReply {
    pub ok: bool,
    pub pool_id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct JoinRequest {
    pub node: String,
    pub public_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct JoinReply {
    pub ok: bool,
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ApproveRequest {
    pub code: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct RevokeRequest {
    pub node: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerifyAuthReply {
    pub ok: bool,
    pub public_key: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PoolNode {
    pub name: String,
    pub public_key: String,
    pub approved: bool,
    pub dek_version: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PoolNodesReply {
    pub nodes: Vec<PoolNode>,
    pub setup_done: bool,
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

    #[test]
    fn auth_sign_verify_roundtrip() {
        let sk = [7u8; 32];
        let pk = public_key_hex(&sk);
        let auth = sign_auth(&sk, "pc", "POST", "/s/s1/renew", 1_000, "n1");
        assert!(verify_auth(&auth, "POST", "/s/s1/renew", 1_000, &pk).is_ok());
        // 路径 / 时间 / nonce / 签名任一改动都拒
        assert_eq!(
            verify_auth(&auth, "POST", "/s/s1/report", 1_000, &pk),
            Err(AuthError::VerificationFailed)
        );
        assert_eq!(
            verify_auth(&auth, "POST", "/s/s1/renew", 1_000_000, &pk),
            Err(AuthError::ClockSkew {
                ts: 1_000,
                now: 1_000_000
            })
        );
        let mut tampered = auth.clone();
        tampered.nonce = "n2".into();
        assert_eq!(
            verify_auth(&tampered, "POST", "/s/s1/renew", 1_000, &pk),
            Err(AuthError::VerificationFailed)
        );
        // 别人的公钥验不过
        assert_eq!(
            verify_auth(&auth, "POST", "/s/s1/renew", 1_000, &public_key_hex(&[8u8; 32])),
            Err(AuthError::VerificationFailed)
        );
    }

    #[test]
    fn auth_header_is_json_and_path_parses_pool_actions() {
        let sk = [9u8; 32];
        let auth = sign_auth(&sk, "nas", "GET", "/pool/nodes", 42, "n3");
        let raw = serde_json::to_string(&auth).unwrap();
        let back: Auth = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, auth);
        assert_eq!(
            parse_path("/pool/verify-auth/pc/n1/1000"),
            Some(CoordinatorPath::Pool {
                action: PoolAction::VerifyAuth,
            })
        );
    }
}
