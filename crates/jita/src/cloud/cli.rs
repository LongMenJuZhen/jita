//! `jita cloud deploy|status|destroy`（文档 13 阶段 5）。
//!
//! 与界面里的「多机」页共用同一份部署代码；API Token 只在内存里，
//! 不写日志、不落盘。开发环境没有嵌入 worker 包时明确打印跳过原因。

use anyhow::{Context, Result, bail};
use jita_core::config::{self, CoordinatorSettings};
use jita_core::coordinator::CoordinatorClient;
use jita_core::crypto::NodeIdentity;
use jita_protocol::coordinator::{PoolInitReply, PoolInitRequest, public_key_hex};
use serde_json::json;
use std::path::{Path, PathBuf};

use crate::cli::CloudCommand;
use crate::cloud::deploy::{CfClient, DEFAULT_API_BASE};
use crate::cloud::http_client::HttpCoordinatorClient;

pub fn run(command: CloudCommand) -> Result<()> {
    match command {
        CloudCommand::Deploy {
            token,
            account_id,
            worker_name,
            bundle,
            setup_token,
            api_base,
            node_name,
        } => deploy(token, account_id, worker_name, bundle, setup_token, api_base, node_name),
        CloudCommand::Status => status(),
        CloudCommand::Disconnect { force } => {
            println!("{}", crate::cloud::migration::disconnect_command(force)?);
            Ok(())
        }
        CloudCommand::Destroy {
            token,
            account_id,
            worker_name,
            api_base,
            yes,
        } => destroy(token, account_id, worker_name, api_base, yes),
    }
}

fn api_token(arg: Option<String>) -> Option<String> {
    arg.or_else(|| std::env::var("JITA_CF_API_TOKEN").ok())
        .filter(|s| !s.trim().is_empty())
}

fn api_base(arg: Option<String>) -> String {
    arg.unwrap_or_else(|| {
        std::env::var("JITA_CF_API_BASE").unwrap_or_else(|_| DEFAULT_API_BASE.into())
    })
}

fn account_id(arg: Option<String>, token: &str, base: &str) -> Result<String> {
    if let Some(a) = arg.or_else(|| std::env::var("JITA_CF_ACCOUNT_ID").ok()) {
        return Ok(a);
    }
    let probe = CfClient::new(token, "", base);
    probe
        .list_accounts()?
        .into_iter()
        .next()
        .context("账号下没有可用的 account id，请用 --account-id 指定")
}

fn worker_name(arg: Option<String>) -> String {
    arg.unwrap_or_else(|| {
        std::env::var("JITA_CF_WORKER_NAME").unwrap_or_else(|_| "jita-coordinator".into())
    })
}

fn node_name(arg: Option<String>) -> String {
    arg.unwrap_or_else(|| "local".into())
}

fn identity_path() -> PathBuf {
    config::coordinator_config_path()
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("node.key")
}

/// 节点身份只存本机（0600，64 字节 = ed25519 + x25519 私钥）。
fn load_identity(node: &str) -> Result<NodeIdentity> {
    let path = identity_path();
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(bytes) = hex_decode(text.trim()) {
            if bytes.len() == 64 {
                let mut ed = [0u8; 32];
                let mut x = [0u8; 32];
                ed.copy_from_slice(&bytes[..32]);
                x.copy_from_slice(&bytes[32..]);
                return Ok(NodeIdentity::from_secret_bytes(node, ed, x));
            }
        }
    }
    let id = NodeIdentity::generate(node);
    let mut raw = Vec::with_capacity(64);
    raw.extend_from_slice(&id.ed25519_secret_bytes());
    raw.extend_from_slice(&id.x25519_secret_bytes());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, hex_encode(&raw))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(id)
}

/// 供 migration 复用：取本机节点身份的 ed25519 私钥（用于签名请求）。
pub fn load_identity_public(node: &str) -> Result<[u8; 32]> {
    Ok(load_identity(node)?.ed25519_secret_bytes())
}

fn random_setup_token() -> String {
    // 32 字节随机，一次性；用节点身份生成器取随机源
    public_key_hex(&NodeIdentity::generate("setup").ed25519_secret_bytes())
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

fn hex_decode(s: &str) -> Result<Vec<u8>> {
    if s.len() % 2 != 0 {
        bail!("hex 长度不是偶数");
    }
    let b = s.as_bytes();
    (0..b.len())
        .step_by(2)
        .map(|i| {
            let hi = (b[i] as char).to_digit(16).context("hex 非法")?;
            let lo = (b[i + 1] as char).to_digit(16).context("hex 非法")?;
            Ok(((hi << 4) | lo) as u8)
        })
        .collect()
}

fn deploy(
    token: Option<String>,
    account: Option<String>,
    name: Option<String>,
    bundle: Option<PathBuf>,
    setup_token: Option<String>,
    base: Option<String>,
    node: Option<String>,
) -> Result<()> {
    let Some(token) = api_token(token) else {
        println!("跳过：未提供 Cloudflare API Token（--token 或 JITA_CF_API_TOKEN）。Token 不会保存。");
        return Ok(());
    };
    let bundle = bundle
        .or_else(|| std::env::var_os("JITA_WORKER_BUNDLE").map(PathBuf::from))
        .filter(|p| p.exists());
    let Some(bundle) = bundle else {
        println!(
            "跳过：开发环境未嵌入 worker 包。用 --bundle <目录> 指向 worker-build 产物（index.js + index_bg.wasm，即 crates/worker/build）。"
        );
        return Ok(());
    };
    let index_js = std::fs::read(bundle.join("index.js"))
        .with_context(|| format!("读取 {}/index.js", bundle.display()))?;
    let wasm = std::fs::read(bundle.join("index_bg.wasm"))
        .with_context(|| format!("读取 {}/index_bg.wasm", bundle.display()))?;

    let base = api_base(base);
    let account_id = account_id(account, &token, &base)?;
    let name = worker_name(name);
    let node = node_name(node);
    let setup_token = setup_token.unwrap_or_else(random_setup_token);
    let client = CfClient::new(&token, &account_id, &base);
    let deployed = client.deploy(&name, &index_js, &wasm, &setup_token)?;

    // 部署成功后用一次性 SETUP_TOKEN 登记第一个节点，拿到 pool_id
    let identity = load_identity(&node)?;
    let http = HttpCoordinatorClient::new(&deployed.url, &node, identity.ed25519_secret_bytes());
    let request = PoolInitRequest {
        setup_token,
        node: node.clone(),
        public_key: public_key_hex(&identity.ed25519_secret_bytes()),
    };
    // 新启用的 workers.dev 子域要几秒到几十秒才生效，期间返回 404（error code 1042）。
    // 真实部署实测会碰到，所以在截止时间内退避重试，而不是直接判部署失败。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    let init: PoolInitReply = loop {
        match http.post_public("/pool/init", &request) {
            Ok(reply) => break reply,
            Err(e) => {
                let msg = e.to_string();
                let propagating = msg.starts_with("404") || msg.contains("1042");
                if !propagating || std::time::Instant::now() >= deadline {
                    return Err(e).context("登记第一个节点（workers.dev 子域可能尚未生效）");
                }
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
        }
    };
    if !init.ok {
        bail!("登记第一个节点失败：{}", init.error.unwrap_or_default());
    }
    let path = config::coordinator_config_path();
    let settings = CoordinatorSettings {
        url: deployed.url.clone(),
        pool_id: init.pool_id.clone(),
        node_name: node.clone(),
    };
    config::save_coordinator(&path, &settings)?;
    println!(
        "{}",
        json!({
            "ok": true,
            "url": deployed.url,
            "pool_id": init.pool_id,
            "node": node,
            "config": path.display().to_string(),
            "token_saved": false,
        })
    );
    Ok(())
}

fn status() -> Result<()> {
    println!("{}", status_json()?);
    Ok(())
}

/// 供「多机」页复用（GUI 只读这个 JSON，不自己造状态）。
pub fn status_json() -> Result<serde_json::Value> {
    let Some(settings) = config::effective_coordinator() else {
        return Ok(
            json!({"mode": "single", "coordinator": null, "note": "单机已完整可用，多机才需要 Cloudflare"}),
        );
    };
    let identity = load_identity(&settings.node_name)?;
    let http = HttpCoordinatorClient::new(
        &settings.url,
        &settings.node_name,
        identity.ed25519_secret_bytes(),
    );
    let health = http.health()?;
    let nodes = http.pool_nodes()?;
    Ok(json!({
        "mode": "multi",
        "url": settings.url,
        "pool_id": settings.pool_id,
        "node": settings.node_name,
        "health": health,
        "nodes": nodes.nodes,
        "setup_done": nodes.setup_done,
    }))
}

fn destroy(
    token: Option<String>,
    account: Option<String>,
    name: Option<String>,
    base: Option<String>,
    yes: bool,
) -> Result<()> {
    let Some(token) = api_token(token) else {
        println!("跳过：销毁 coordinator 需要 API Token（--token 或 JITA_CF_API_TOKEN）。");
        return Ok(());
    };
    if !yes {
        println!("跳过：销毁 coordinator 不可撤销，请显式加 --yes 二次确认。");
        return Ok(());
    }
    let base = api_base(base);
    let account_id = account_id(account, &token, &base)?;
    let name = worker_name(name);
    CfClient::new(&token, &account_id, &base).delete_script(&name)?;
    println!(
        "{}",
        json!({"ok": true, "destroyed": name, "note": "coordinator.toml 保留；用 jita cloud disconnect 退回单机"})
    );
    Ok(())
}
