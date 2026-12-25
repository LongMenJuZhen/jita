//! 本机 → Cloudflare coordinator（Worker）的 HTTP 客户端。
//!
//! 目前只实现在线状态需要的接口：健康检查、节点心跳、节点列表。
//! 连接信息来自 `Profile.coordinator`，不把 token 打进日志。

use crate::profile::Profile;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::sync::Once;
use std::time::Duration;

const AUTH_HEADER: &str = "x-jita-token";

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HealthReply {
    pub ok: bool,
    pub service: String,
    pub now_ms: u64,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NodeInfo {
    pub name: String,
    pub last_seen_ms: u64,
    pub online: bool,
}

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PoolNodesReply {
    pub ok: bool,
    pub now_ms: u64,
    pub heartbeat_ms: u64,
    pub offline_after_ms: u64,
    pub nodes: Vec<NodeInfo>,
    pub online: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HeartbeatReply {
    pub ok: bool,
    pub now_ms: u64,
    pub node: String,
    pub last_seen_ms: u64,
    pub online: bool,
    pub error: Option<String>,
}

pub struct CoordinatorClient {
    base_url: String,
    token: Option<String>,
}

impl CoordinatorClient {
    pub fn new(profile: &Profile) -> Result<Self> {
        let base_url = profile
            .coordinator
            .url
            .trim()
            .trim_end_matches('/')
            .to_owned();
        if base_url.is_empty() {
            bail!("未配置 coordinator.url");
        }
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            bail!("coordinator.url 必须以 http:// 或 https:// 开头");
        }
        let token = profile.coordinator.token.trim();
        let token = (!token.is_empty()).then(|| token.to_owned());
        Ok(Self { base_url, token })
    }

    pub fn health(&self) -> Result<HealthReply> {
        let mut reply: HealthReply = self.get_json("/health")?;
        if !reply.ok {
            bail!(
                "coordinator 返回错误：{}",
                reply.error.take().unwrap_or_default()
            );
        }
        Ok(reply)
    }

    pub fn nodes(&self) -> Result<PoolNodesReply> {
        let mut reply: PoolNodesReply = self.get_json("/pool/nodes")?;
        if !reply.ok {
            bail!(
                "获取节点列表失败：{}",
                reply.error.take().unwrap_or_default()
            );
        }
        Ok(reply)
    }

    pub fn heartbeat(&self, node: &str) -> Result<HeartbeatReply> {
        let node = node.trim();
        if node.is_empty() {
            bail!("未配置 node.name");
        }
        let mut reply: HeartbeatReply =
            self.post_json("/pool/heartbeat", &json!({ "node": node }))?;
        if !reply.ok {
            bail!("心跳被拒：{}", reply.error.take().unwrap_or_default());
        }
        Ok(reply)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let mut req = agent().get(&self.url(path));
        if let Some(token) = &self.token {
            req = req.header(AUTH_HEADER, token);
        }
        let mut resp = req.call().with_context(|| format!("GET {path}"))?;
        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            let detail = resp.body_mut().read_to_string().unwrap_or_default();
            bail!("{code} {detail}");
        }
        Ok(resp.body_mut().read_json::<T>()?)
    }

    fn post_json<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        let mut req = agent().post(&self.url(path));
        if let Some(token) = &self.token {
            req = req.header(AUTH_HEADER, token);
        }
        let mut resp = req
            .send_json(body)
            .with_context(|| format!("POST {path}"))?;
        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            let detail = resp.body_mut().read_to_string().unwrap_or_default();
            bail!("{code} {detail}");
        }
        Ok(resp.body_mut().read_json::<T>()?)
    }
}

fn agent() -> ureq::Agent {
    static TLS_INIT: Once = Once::new();
    TLS_INIT.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
    ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(10)))
            .build(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::CoordinatorProfile;

    fn profile(url: &str, token: &str) -> Profile {
        Profile {
            coordinator: CoordinatorProfile {
                url: url.into(),
                token: token.into(),
            },
            ..Profile::default()
        }
    }

    #[test]
    fn client_requires_url() {
        assert!(CoordinatorClient::new(&profile("", "")).is_err());
        assert!(CoordinatorClient::new(&profile("ftp://example.com", "")).is_err());
        let client = CoordinatorClient::new(&profile("https://example.com/", "t")).unwrap();
        assert_eq!(client.url("/health"), "https://example.com/health");
        assert_eq!(client.token.as_deref(), Some("t"));
    }

    #[test]
    fn pool_reply_deserializes_worker_json() {
        let reply: PoolNodesReply = serde_json::from_str(
            r#"{
                "ok": true,
                "now_ms": 1000,
                "heartbeat_ms": 5000,
                "offline_after_ms": 15000,
                "nodes": [
                    {"name": "a", "last_seen_ms": 900, "online": true},
                    {"name": "b", "last_seen_ms": 100, "online": false}
                ],
                "online": ["a"]
            }"#,
        )
        .unwrap();
        assert!(reply.ok);
        assert_eq!(reply.nodes.len(), 2);
        assert_eq!(reply.online, vec!["a"]);
    }
}
