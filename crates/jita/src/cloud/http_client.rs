//! 节点 → coordinator 的真实 HTTP 客户端（文档 13 阶段 4）。
//! 实现 `jita_core::coordinator::CoordinatorClient`；本地模拟 coordinator
//! 与生产 Worker 走同一份契约、同一份签名规范。

use anyhow::{Context, Result};
use jita_core::coordinator::CoordinatorClient;
use jita_protocol::coordinator::{
    AUTH_HEADER, HealthReply, PoolNodesReply, RenewReply, RenewRequest, ReportRequest,
    SessionAction, StatusReply, session_path, sign_auth,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::sync::atomic::{AtomicU64, Ordering};

/// 不把 4xx/5xx 当传输错误：状态码交给降级决策判断。
/// 每个请求都有截止时间（文档 00「可靠」）：coordinator 卡住时续约线程、
/// 热备轮询都不能无限等待。
fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .http_status_as_error(false)
            .timeout_global(Some(std::time::Duration::from_secs(10)))
            .build(),
    )
}

pub struct HttpCoordinatorClient {
    base_url: String,
    node: String,
    secret: [u8; 32],
    nonce_counter: AtomicU64,
}

impl HttpCoordinatorClient {
    pub fn new(base_url: &str, node: &str, secret: [u8; 32]) -> Self {
        // ureq 3 的 rustls 后端需要应用侧安装一个 crypto provider
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            node: node.to_owned(),
            secret,
            nonce_counter: AtomicU64::new(0),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }

    fn auth_header(&self, method: &str, path: &str) -> Result<String> {
        let ts = Self::now_ms();
        let n = self.nonce_counter.fetch_add(1, Ordering::SeqCst);
        // nonce 只需唯一；防伪造靠签名，防重放靠服务端窗口内去重
        let nonce = format!("{}-{}", ts, n);
        let auth = sign_auth(&self.secret, &self.node, method, path, ts, &nonce);
        Ok(serde_json::to_string(&auth)?)
    }

    /// 带签名的 POST；非 2xx 转成带状态码的错误文本，供降级决策识别。
    fn signed_post<B, R>(&self, path: &str, body: &B) -> Result<R>
    where
        B: Serialize,
        R: DeserializeOwned,
    {
        let header = self.auth_header("POST", path)?;
        let mut resp = agent().post(&self.url(path))
            .header(AUTH_HEADER, &header)
            .send_json(body)
            .with_context(|| format!("POST {path}"))?;
        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            let detail = resp.body_mut().read_to_string().unwrap_or_default();
            anyhow::bail!("{} {}", code, detail);
        }
        Ok(resp.body_mut().read_json::<R>()?)
    }

    /// 公开入口：部署/接入流程用（init / join / approve / revoke）。
    pub fn post_public<B, R>(&self, path: &str, body: &B) -> Result<R>
    where
        B: Serialize,
        R: DeserializeOwned,
    {
        let mut resp = agent().post(&self.url(path))
            .send_json(body)
            .with_context(|| format!("POST {path}"))?;
        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            anyhow::bail!("{} {}", code, resp.body_mut().read_to_string().unwrap_or_default());
        }
        Ok(resp.body_mut().read_json::<R>()?)
    }

    /// 带签名的 GET（读名册等需要已批准节点身份的接口）。
    pub fn get_signed<R: DeserializeOwned>(&self, path: &str) -> Result<R> {
        let header = self.auth_header("GET", path)?;
        let mut resp = agent()
            .get(&self.url(path))
            .header(AUTH_HEADER, &header)
            .call()
            .with_context(|| format!("GET {path}"))?;
        if !resp.status().is_success() {
            anyhow::bail!(
                "{} {}",
                resp.status().as_u16(),
                resp.body_mut().read_to_string().unwrap_or_default()
            );
        }
        Ok(resp.body_mut().read_json::<R>()?)
    }

    pub fn get_public<R: DeserializeOwned>(&self, path: &str) -> Result<R> {
        let mut resp = agent().get(&self.url(path))
            .call()
            .with_context(|| format!("GET {path}"))?;
        Ok(resp.body_mut().read_json::<R>()?)
    }
}

impl CoordinatorClient for HttpCoordinatorClient {
    fn health(&self) -> Result<HealthReply> {
        self.get_public("/health")
    }

    fn renew(&self, session_id: &str, req: &RenewRequest) -> Result<RenewReply> {
        let path = session_path(session_id, SessionAction::Renew);
        match self.signed_post::<_, RenewReply>(&path, req) {
            Ok(r) => Ok(r),
            // 401/403 不是网络故障，交给 classify 走「被拒」分支，不重试轰炸
            Err(e) => {
                let msg = e.to_string();
                if msg.starts_with("401") || msg.starts_with("403") {
                    Ok(RenewReply {
                        ok: false,
                        epoch: req.epoch,
                        error: Some(msg),
                    })
                } else {
                    Err(e)
                }
            }
        }
    }

    fn report(&self, session_id: &str, req: &ReportRequest) -> Result<()> {
        let path = session_path(session_id, SessionAction::Report);
        let _: serde_json::Value = self.signed_post(&path, req)?;
        Ok(())
    }

    fn pool_nodes(&self) -> Result<PoolNodesReply> {
        self.get_signed("/pool/nodes")
    }

    fn release(&self, session_id: &str, req: &RenewRequest) -> Result<()> {
        let path = session_path(session_id, SessionAction::Release);
        let reply: serde_json::Value = self.signed_post(&path, req)?;
        anyhow::ensure!(
            reply["ok"] == true,
            "释放租约被拒：{}",
            reply["error"].as_str().unwrap_or_default()
        );
        Ok(())
    }

    fn status(&self, session_id: &str) -> Result<StatusReply> {
        self.status_signed(session_id)
    }
}

impl HttpCoordinatorClient {
    /// 带签名查询会话状态（退回单机时用它读 coordinator 的 epoch）。
    pub fn status_signed(&self, session_id: &str) -> Result<StatusReply> {
        let path = session_path(session_id, SessionAction::Status);
        let header = self.auth_header("GET", &path)?;
        let mut resp = agent()
            .get(&self.url(&path))
            .header(AUTH_HEADER, &header)
            .call()
            .with_context(|| format!("GET {path}"))?;
        if !resp.status().is_success() {
            anyhow::bail!(
                "{} {}",
                resp.status().as_u16(),
                resp.body_mut().read_to_string().unwrap_or_default()
            );
        }
        Ok(resp.body_mut().read_json::<StatusReply>()?)
    }
}

/// 便于部署流程从环境变量/配置读取固定私钥（节点身份持久化在阶段 6 接）。
pub fn secret_from_hex(s: &str) -> Result<[u8; 32]> {
    let bytes = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
        .collect::<Result<Vec<u8>, _>>()?;
    bytes
        .try_into()
        .map_err(|v: Vec<u8>| anyhow::anyhow!("私钥应为 32 字节，实际 {}", v.len()))
}

