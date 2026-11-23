//! 多机接力的节点侧胶水（文档 02「租约与自动替补」、文档 13 第 6 节）。
//!
//! - [`MultiNode`]：配置了 coordinator 时的本节点身份、签名客户端、名册里的
//!   其他节点（iroh 地址）。agent-run（driver）与 daemon（热备）共用。
//! - [`RunSpec`]：driver 续跑会话用的参数，随复制批次发给热备；热备被授予
//!   租约后照此启动 agent 循环。
//! - 地址簿 `peers.json`（与 `coordinator.toml` 同目录，可选）：节点名 →
//!   iroh `EndpointAddr`。生产里不需要（按节点公钥经 n0 地址服务查找），
//!   本机多节点验收和离线局域网用它给出直连地址。

use anyhow::{Context, Result};
use iroh::EndpointAddr;
use jita_core::config;
use jita_core::coordinator::CoordinatorClient;
use jita_core::repl_live::{Peer, endpoint_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::cloud::http_client::HttpCoordinatorClient;

pub struct MultiNode {
    pub node: String,
    pub secret: [u8; 32],
    pub client: Arc<HttpCoordinatorClient>,
}

impl MultiNode {
    /// 未配置 coordinator（单机）时返回 None，行为完全不变。
    pub fn load() -> Result<Option<Self>> {
        let Some(settings) = config::effective_coordinator() else {
            return Ok(None);
        };
        let node = if settings.node_name.trim().is_empty() {
            "local".to_owned()
        } else {
            settings.node_name.clone()
        };
        let secret = crate::cloud::cli::load_identity_public(&node)?;
        let client = Arc::new(HttpCoordinatorClient::new(&settings.url, &node, secret));
        Ok(Some(Self { node, secret, client }))
    }

    pub fn dyn_client(&self) -> Arc<dyn CoordinatorClient> {
        self.client.clone()
    }

    /// 名册里其他已批准节点（带截止时间）。查不到返回 Err，由调用方决定保守策略。
    pub async fn peers(&self) -> Result<Vec<PoolPeer>> {
        let client = self.client.clone();
        let reply = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || client.pool_nodes()),
        )
        .await
        .context("查询名册超时")???;
        let book = load_address_book();
        let mut out = Vec::new();
        for n in reply.nodes {
            if !n.approved || n.name == self.node {
                continue;
            }
            let Ok(id) = endpoint_id(&n.public_key) else {
                continue;
            };
            let addr = match book.get(&n.name) {
                Some(a) if a.id == id => a.clone(),
                _ => EndpointAddr::new(id),
            };
            out.push(PoolPeer { name: n.name, addr });
        }
        Ok(out)
    }
}

#[derive(Clone, Debug)]
pub struct PoolPeer {
    pub name: String,
    pub addr: EndpointAddr,
}

impl PoolPeer {
    pub fn to_peer(&self) -> Peer {
        Peer { name: self.name.clone(), addr: self.addr.clone() }
    }
}

pub fn address_book_path() -> PathBuf {
    config::coordinator_config_path()
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("peers.json")
}

fn load_address_book() -> BTreeMap<String, EndpointAddr> {
    std::fs::read(address_book_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// 续跑参数。只透传与「同一个任务」有关的环境变量，不带凭据。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunSpec {
    pub steps: usize,
    pub step_delay_ms: u64,
    pub checkpoints: bool,
    pub container: bool,
    pub browser: bool,
    pub provider: bool,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl RunSpec {
    pub fn from_config(cfg: &jita_session::M0Config) -> Self {
        // 只有这些变量决定「跑的是同一个任务」；密钥一律不进复制流
        const PASS_ENV: [&str; 6] = [
            "JITA_AGENT",
            "JITA_PROVIDER_MODEL",
            "JITA_SCRIPTED_TOOL",
            "JITA_SCRIPTED_ARGS",
            "JITA_TOOL_TIMEOUT_MS",
            "JITA_PERMISSION_UNATTENDED",
        ];
        let env = PASS_ENV
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| ((*k).to_owned(), v)))
            .collect();
        Self {
            steps: cfg.steps,
            step_delay_ms: cfg.step_delay_ms,
            checkpoints: cfg.checkpoints,
            container: cfg.container,
            browser: cfg.browser,
            provider: cfg.provider,
            env,
        }
    }

    /// 构造 `jita dev agent-run` 子进程（标准输入输出不继承）。
    pub fn command(&self, session: &str, dir: &Path, workspace: &Path) -> Result<std::process::Command> {
        use std::process::Stdio;
        let exe = std::env::current_exe().context("找不到 jita 可执行文件")?;
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("dev")
            .arg("agent-run")
            .arg("--session")
            .arg(session)
            .arg("--dir")
            .arg(dir)
            .arg("--workspace")
            .arg(workspace)
            .arg("--steps")
            .arg(self.steps.to_string())
            .arg("--step-delay-ms")
            .arg(self.step_delay_ms.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (flag, on) in [
            ("--checkpoints", self.checkpoints),
            ("--container", self.container),
            ("--browser", self.browser),
            ("--provider", self.provider),
        ] {
            if on {
                cmd.arg(flag);
            }
        }
        for (k, v) in &self.env {
            if k.starts_with("JITA_") {
                cmd.env(k, v);
            }
        }
        Ok(cmd)
    }
}

/// 开始回合前追平（文档 02「如果自己的副本不是最新的，先从其他节点追平」）：
/// coordinator 上的持有人不是本节点时，先从它（连不上就试其他节点）逐条拉取。
/// 都连不上时照常开始并告警：之后对方回来推送时，多出的旧提交会拆成分叉会话，
/// 不会丢。单机时什么都不做。
/// 开始回合前追平的结果：上一个持有人（不是本节点时）和拆出的分叉会话。
#[derive(Clone, Debug, Default)]
pub struct CatchUp {
    pub previous: Option<String>,
    pub forked: Option<String>,
}

pub async fn catch_up_before_turn(dir: &Path, session: &str, workspace: &Path) -> Result<CatchUp> {
    let Some(multi) = MultiNode::load()? else {
        return Ok(CatchUp::default());
    };
    let client = multi.client.clone();
    let sid = session.to_owned();
    let status = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || client.status(&sid)),
    )
    .await;
    let Ok(Ok(Ok(st))) = status else {
        return Ok(CatchUp::default()); // coordinator 不可达：交给租约降级规则
    };
    if st.holder == multi.node || st.holder == jita_arbiter::BOOTSTRAP_HOLDER {
        return Ok(CatchUp::default());
    }
    let mut out = CatchUp { previous: Some(st.holder.clone()), forked: None };
    let Ok(mut peers) = multi.peers().await else {
        return Ok(out);
    };
    // 上一个持有人优先，其次按副本 seq 从新到旧
    peers.sort_by_key(|p| {
        (
            p.name != st.holder,
            std::cmp::Reverse(st.replica_seq.get(&p.name).copied().unwrap_or(0)),
        )
    });
    std::fs::create_dir_all(workspace)?;
    let endpoint = jita_core::repl_live::bind_dialer(multi.secret).await?;
    let mut done = false;
    for peer in &peers {
        match jita_core::repl_live::catch_up(&endpoint, &peer.to_peer(), dir, session, workspace).await {
            Ok((seq, forked)) => {
                if let Some(f) = forked {
                    eprintln!("jita: {session} 本地有未推送的旧提交，已另存为分叉会话 {f}");
                    out.forked = Some(f);
                }
                eprintln!("jita: {session} 已从 {} 追平到 seq {seq}", peer.name);
                done = true;
                break;
            }
            Err(e) => eprintln!("jita: 从 {} 追平 {session} 失败: {e}", peer.name),
        }
    }
    endpoint.close().await;
    if !done {
        eprintln!("jita: {session} 上一个持有人 {} 不可达，在本地副本上继续", st.holder);
    }
    Ok(out)
}

/// 同步调用方（执行器）用：在独立线程的运行时里跑，避免嵌套 tokio 运行时。
pub fn catch_up_before_turn_blocking(dir: &Path, session: &str, workspace: &Path) -> Result<CatchUp> {
    let (dir, session, workspace) = (dir.to_owned(), session.to_owned(), workspace.to_owned());
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(catch_up_before_turn(&dir, &session, &workspace))
    })
    .join()
    .map_err(|_| anyhow::anyhow!("追平线程崩溃"))?
}
