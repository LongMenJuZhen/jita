//! M2/M3 节点间实时复制（文档 02「每次提交后立即推送」、文档 01「iroh 组网」）。
//!
//! - **driver 侧** [`Pusher`]：agent 循环所在进程里，每个热备一个后台任务，
//!   盯着会话日志，把新记录逐条做成 [`Batch`]（快照与浏览器状态内嵌，先于引用
//!   它的记录到达）经 iroh 推过去；热备回 ack 后更新 [`ReplicaAck`]，外部副作用
//!   闸门据此判断「至少一个热备已确认当前 seq」。断线后重连，从热备报告的
//!   seq 续传（重连后自动追平）。每 [`HELLO_EVERY`] 发一次 `Hello` 当心跳。
//! - **热备侧** [`StandbyHub`]：daemon 里接收批次，按 seq 应用到本机副本，
//!   拒收旧 epoch；记录最后一次听到 driver 的时间，供 daemon 判断要不要去
//!   coordinator 查自己是否已被授予租约。
//!
//! 会话内容只走 iroh（端到端加密，打洞失败才经 n0 中继转发密文），不经
//! Cloudflare。连接两端都用节点身份（ed25519）作为 iroh 密钥，热备只接受
//! 名册里已批准节点的连接。

use anyhow::{Context, Result, bail};
use iroh::{Endpoint, EndpointAddr, PublicKey, SecretKey, endpoint::presets};
use jita_protocol::{Epoch, Seq};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::replication::{Applied, Batch, StandbyReplicator, build_batch, frame_ranges};

pub const LIVE_ALPN: &[u8] = b"jita/repl/2";
/// 心跳间隔：driver 空闲（长工具调用）时也让热备知道它还活着
pub const HELLO_EVERY: Duration = Duration::from_secs(3);
/// 每个请求的截止时间（文档 00「可靠」：不让推送任务无限等待）
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_MESSAGE: usize = 256 * 1024 * 1024;

/// `JITA_IROH_LOCAL=1`：只用直连地址，不发布、不查询 n0 的地址服务、不走中继。
/// 本机多节点验收和离线环境用它；生产默认用 n0（打洞 + 中继）。
pub fn local_only() -> bool {
    std::env::var("JITA_IROH_LOCAL").is_ok_and(|v| v == "1")
}

/// 热备（daemon）的 endpoint：用节点身份，监听给定 ALPN，并发布自己的地址。
pub async fn bind_listener(secret: [u8; 32], alpns: Vec<Vec<u8>>) -> Result<Endpoint> {
    let key = SecretKey::from_bytes(&secret);
    let ep = if local_only() {
        Endpoint::builder(presets::Minimal)
            .secret_key(key)
            .alpns(alpns)
            .bind()
            .await?
    } else {
        Endpoint::builder(presets::N0)
            .secret_key(key)
            .alpns(alpns)
            .bind()
            .await?
    };
    Ok(ep)
}

/// driver 的 endpoint：同一节点身份，只拨出。不发布地址——同一台机器上
/// daemon 已经用这个身份发布了，driver 再发布会把 daemon 的地址顶掉。
pub async fn bind_dialer(secret: [u8; 32]) -> Result<Endpoint> {
    use iroh::address_lookup::{DnsAddressLookup, PkarrResolver};
    let key = SecretKey::from_bytes(&secret);
    let ep = if local_only() {
        Endpoint::builder(presets::Minimal).secret_key(key).bind().await?
    } else {
        Endpoint::builder(presets::Minimal)
            .secret_key(key)
            .address_lookup(PkarrResolver::n0_dns())
            .address_lookup(DnsAddressLookup::n0_dns())
            .relay_mode(iroh::endpoint::default_relay_mode())
            .bind()
            .await?
    };
    Ok(ep)
}

/// 名册里的公钥（hex）转 iroh 的 EndpointId。
pub fn endpoint_id(public_key_hex: &str) -> Result<PublicKey> {
    let s = public_key_hex.trim();
    if s.len() != 64 {
        bail!("节点公钥应为 64 位 hex：{s}");
    }
    let mut bytes = [0u8; 32];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).context("节点公钥不是 hex")?;
    }
    Ok(PublicKey::from_bytes(&bytes)?)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ReplMsg {
    /// 连接建立和心跳：热备回自己的下一个期望 seq
    Hello {
        session_id: String,
        epoch: Epoch,
        #[serde(default)]
        run: Option<Value>,
    },
    Batch { batch: Batch },
    /// driver 回合正常结束并已释放租约：热备不必再盯这个会话
    Released { session_id: String, epoch: Epoch },
    /// 开始回合前追平：向上一个持有人按 seq 拉一条记录（文档 02「先从其他节点追平」）
    Fetch { session_id: String, seq: Seq },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplReply {
    pub next: Seq,
    #[serde(default)]
    pub error: Option<String>,
    /// 本次应用把本地多出的提交另存成了分叉会话
    #[serde(default)]
    pub forked: Option<String>,
    /// 热备副本当前的 epoch。比 driver 旧时，driver 从自己 epoch 开始的那条
    /// 记录重发，让回来的旧 driver 在分叉点上拆出分叉会话。
    #[serde(default)]
    pub epoch: Epoch,
    /// `Fetch` 的结果；`next` 是对方日志的记录总数
    #[serde(default)]
    pub batch: Option<Batch>,
}

impl ReplReply {
    fn ok(next: Seq, epoch: Epoch) -> Self {
        Self { next, error: None, forked: None, epoch, batch: None }
    }
    fn err(e: impl ToString) -> Self {
        Self { next: 0, error: Some(e.to_string()), forked: None, epoch: 0, batch: None }
    }
}

/// 开始回合前从 `peer` 追平本地日志（含工作区快照与浏览器状态）。
/// 返回 (追平后的 seq, 是否拆出了分叉会话)。对方没有这个会话时什么都不做。
pub async fn catch_up(
    endpoint: &Endpoint,
    peer: &Peer,
    dir: &Path,
    session_id: &str,
    workspace: &Path,
) -> Result<(Seq, Option<String>)> {
    let conn = tokio::time::timeout(
        Duration::from_secs(5),
        endpoint.connect(peer.addr.clone(), LIVE_ALPN),
    )
    .await
    .context("连接上一个持有人超时")??;
    let mut repl = StandbyReplicator::new(dir, session_id, dir, workspace)?;
    let fetch = |seq| ReplMsg::Fetch { session_id: session_id.to_owned(), seq };
    let log_path = crate::log_path(dir, session_id);
    let local_frame = |seq: Seq| -> Option<Vec<u8>> {
        let bytes = std::fs::read(&log_path).ok()?;
        let (a, b) = *frame_ranges(&bytes).ok()?.get(seq as usize)?;
        Some(bytes[a..b].to_vec())
    };
    // 先比对本地最后一条：相同就只拉后面的；不同说明历史在更早处分叉，从头比对
    let local_next = repl.last_seq();
    let mut seq = 0;
    if local_next > 0 {
        let reply = request(&conn, &fetch(local_next - 1)).await?;
        if let Some(e) = reply.error {
            bail!("{e}");
        }
        if reply.batch.is_some_and(|b| Some(b.frames) == local_frame(local_next - 1)) {
            seq = local_next;
        }
    }
    let mut forked = None;
    loop {
        let reply = request(&conn, &fetch(seq)).await?;
        if let Some(e) = reply.error {
            bail!("{e}");
        }
        let Some(batch) = reply.batch else { break };
        match repl.apply(&batch) {
            Ok(Applied::Forked { fork_session, .. }) => forked = Some(fork_session),
            Ok(_) => {}
            // 对方是更旧的副本：以本地为准，不再往下追
            Err(e) if e.to_string().contains("拒收旧 epoch") => break,
            Err(e) => return Err(e),
        }
        seq += 1;
        if seq >= reply.next {
            break;
        }
    }
    conn.close(0u32.into(), b"done");
    Ok((repl.last_seq(), forked))
}

/// driver 日志里第一条 epoch 大于 `epoch` 的记录的 seq：这之前的历史是与
/// 旧 epoch 的副本共有的，从这里开始可能分叉。
fn first_seq_after_epoch(log_path: &Path, epoch: Epoch) -> Option<Seq> {
    crate::session_log::replay(log_path)
        .ok()?
        .records
        .iter()
        .find(|r| r.epoch > epoch)
        .map(|r| r.seq)
}

async fn request(conn: &iroh::endpoint::Connection, msg: &ReplMsg) -> Result<ReplReply> {
    let work = async {
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&serde_json::to_vec(msg)?).await?;
        send.finish()?;
        let bytes = recv.read_to_end(1024 * 1024).await?;
        Ok::<_, anyhow::Error>(serde_json::from_slice::<ReplReply>(&bytes)?)
    };
    tokio::time::timeout(REQUEST_TIMEOUT, work)
        .await
        .context("复制请求超时")?
}

// ------------------------------------------------------------------ driver 侧

/// 热备确认进度：外部副作用闸门只读它，不联网。
#[derive(Default, Debug)]
pub struct ReplicaAck {
    online: AtomicUsize,
    /// 还没完成第一次连接尝试的热备数。启动时先按「可能在线」处理，
    /// 免得第一次连上之前的外部副作用绕过副本确认。
    connecting: AtomicUsize,
    /// 所有热备里确认得最远的「下一个 seq」
    acked_next: AtomicU64,
}

impl ReplicaAck {
    /// 有没有热备在线。没有时外部副作用照常执行（文档 02「副本确认」）。
    pub fn peers_online(&self) -> bool {
        self.online.load(Ordering::SeqCst) > 0 || self.connecting.load(Ordering::SeqCst) > 0
    }

    pub fn acked_next(&self) -> Seq {
        self.acked_next.load(Ordering::SeqCst)
    }

    fn record(&self, next: Seq) {
        self.acked_next.fetch_max(next, Ordering::SeqCst);
    }

    /// 等到 `seq` 被至少一个热备确认；没有热备在线时立即返回 true。
    pub async fn wait_acked(&self, seq: Seq, timeout: Duration) -> bool {
        let start = Instant::now();
        loop {
            if !self.peers_online() || self.acked_next() > seq {
                return true;
            }
            if start.elapsed() >= timeout {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub name: String,
    pub addr: EndpointAddr,
}

pub struct Pusher {
    pub ack: Arc<ReplicaAck>,
    log_path: PathBuf,
    release: Arc<Mutex<Option<Epoch>>>,
    stop: Arc<AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    endpoint: Endpoint,
}

struct PushTarget {
    endpoint: Endpoint,
    peer: Peer,
    log_path: PathBuf,
    session_id: String,
    workspace: PathBuf,
    run: Option<Value>,
    ack: Arc<ReplicaAck>,
    release: Arc<Mutex<Option<Epoch>>>,
    stop: Arc<AtomicBool>,
}

impl Pusher {
    pub fn spawn(
        endpoint: Endpoint,
        peers: Vec<Peer>,
        log_path: &Path,
        session_id: &str,
        workspace: &Path,
        run: Option<Value>,
    ) -> Self {
        let ack = Arc::new(ReplicaAck::default());
        ack.connecting.store(peers.len(), Ordering::SeqCst);
        let release = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let tasks = peers
            .into_iter()
            .map(|peer| {
                let target = PushTarget {
                    endpoint: endpoint.clone(),
                    peer,
                    log_path: log_path.to_owned(),
                    session_id: session_id.to_owned(),
                    workspace: workspace.to_owned(),
                    run: run.clone(),
                    ack: ack.clone(),
                    release: release.clone(),
                    stop: stop.clone(),
                };
                tokio::spawn(target.run())
            })
            .collect();
        Self {
            ack,
            log_path: log_path.to_owned(),
            release,
            stop,
            tasks,
            endpoint,
        }
    }

    /// 回合结束：等全部记录被热备确认（最多 `timeout`），返回是否追平。
    /// 没有热备在线时直接返回 true（单机行为）。
    pub async fn flush(&self, timeout: Duration) -> bool {
        let total = match std::fs::read(&self.log_path)
            .ok()
            .and_then(|b| frame_ranges(&b).ok())
        {
            Some(r) => r.len() as Seq,
            None => return false,
        };
        if total == 0 {
            return true;
        }
        self.ack.wait_acked(total - 1, timeout).await
    }

    /// 告诉热备「已释放租约」，然后停掉推送任务。
    pub async fn finish(mut self, released_epoch: Option<Epoch>) {
        if let Some(epoch) = released_epoch {
            *self.release.lock().unwrap() = Some(epoch);
            // 给每个在线任务一点时间把 Released 发出去
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline && self.tasks.iter().any(|t| !t.is_finished()) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        self.stop.store(true, Ordering::SeqCst);
        for t in self.tasks.drain(..) {
            t.abort();
        }
        self.endpoint.close().await;
    }
}

impl PushTarget {
    async fn run(self) {
        let mut backoff = Duration::from_millis(200);
        let mut first = true;
        // 「在线」= 最近一次能连上。连上之后的应用层错误（对方让稍后重试）不算离线，
        // 否则回合结束时的 flush 会在退避间隙误以为没有热备而提前放行。
        let mut reachable = false;
        let mut set_reachable = |on: bool, ack: &ReplicaAck| {
            if on != reachable {
                if on {
                    ack.online.fetch_add(1, Ordering::SeqCst);
                } else {
                    ack.online.fetch_sub(1, Ordering::SeqCst);
                }
                reachable = on;
            }
        };
        while !self.stop.load(Ordering::SeqCst) {
            let outcome = self.session(&mut first, &mut |on| set_reachable(on, &self.ack)).await;
            if std::mem::take(&mut first) {
                self.ack.connecting.fetch_sub(1, Ordering::SeqCst);
            }
            match outcome {
                Ok(true) => {
                    set_reachable(false, &self.ack);
                    return; // 已发 Released
                }
                Ok(false) => {}
                Err(e) => {
                    let msg = e.to_string();
                    // 对方 epoch 更新：本节点已被替补，不再推（文档 02 第一道保险的对侧）
                    if msg.contains("拒收旧 epoch") {
                        eprintln!("jita repl: {} 拒收本节点的批次，停止推送：{msg}", self.peer.name);
                        set_reachable(false, &self.ack);
                        return;
                    }
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(2));
        }
        set_reachable(false, &self.ack);
    }

    /// 一条连接的生命周期。返回 Ok(true) 表示已经通知热备释放、可以退出。
    async fn session(&self, first: &mut bool, reachable: &mut (dyn FnMut(bool) + Send)) -> Result<bool> {
        let conn = match tokio::time::timeout(
            Duration::from_secs(5),
            self.endpoint.connect(self.peer.addr.clone(), LIVE_ALPN),
        )
        .await
        {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                reachable(false);
                return Err(e.into());
            }
            Err(_) => {
                reachable(false);
                bail!("连接热备超时");
            }
        };
        reachable(true);
        let epoch = crate::session_log::replay(&self.log_path)
            .map(|r| r.epoch)
            .unwrap_or(0);
        let hello = ReplMsg::Hello {
            session_id: self.session_id.clone(),
            epoch,
            run: self.run.clone(),
        };
        let reply = request(&conn, &hello).await?;
        if let Some(e) = reply.error {
            bail!("{e}");
        }
        let mut next = reply.next;
        // 已连上：在线计数已加，「连接中」计数在这里减，两者之间不留空档
        if std::mem::take(first) {
            self.ack.connecting.fetch_sub(1, Ordering::SeqCst);
        }
        if reply.epoch < epoch {
            if let Some(start) = first_seq_after_epoch(&self.log_path, reply.epoch) {
                next = next.min(start);
            }
        }
        let result = self.pump(&conn, &mut next).await;
        conn.close(0u32.into(), b"bye");
        result
    }

    async fn pump(&self, conn: &iroh::endpoint::Connection, next: &mut Seq) -> Result<bool> {
        let mut last_hello = Instant::now();
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Ok(false);
            }
            let total = frame_ranges(&std::fs::read(&self.log_path)?)?.len() as Seq;
            if *next < total {
                let mut batch = build_batch(&self.log_path, *next, &self.session_id, &self.workspace)?;
                batch.run = self.run.clone();
                let reply = request(conn, &ReplMsg::Batch { batch }).await?;
                if let Some(e) = reply.error {
                    bail!("{e}");
                }
                *next = reply.next;
                self.ack.record(reply.next);
                continue;
            }
            // 全部追平之后才处理释放，保证热备拿到最后一条记录
            let released = *self.release.lock().unwrap();
            if let Some(epoch) = released {
                request(
                    conn,
                    &ReplMsg::Released { session_id: self.session_id.clone(), epoch },
                )
                .await?;
                return Ok(true);
            }
            if last_hello.elapsed() >= HELLO_EVERY {
                let epoch = crate::session_log::replay(&self.log_path)
                    .map(|r| r.epoch)
                    .unwrap_or(0);
                let reply = request(
                    conn,
                    &ReplMsg::Hello {
                        session_id: self.session_id.clone(),
                        epoch,
                        run: self.run.clone(),
                    },
                )
                .await?;
                if let Some(e) = reply.error {
                    bail!("{e}");
                }
                // 心跳只更新确认进度；推送位置以批次回复为准
                if reply.next >= *next {
                    self.ack.record(reply.next);
                }
                last_hello = Instant::now();
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
}

// ------------------------------------------------------------------ 热备侧

/// daemon 侧对一个副本会话的观察结果，供替补判断。
#[derive(Clone, Debug)]
pub struct ReplicaView {
    pub session_id: String,
    pub next_seq: Seq,
    pub epoch: Epoch,
    pub driver: String,
    pub quiet_for: Duration,
    pub released: bool,
    pub run: Option<Value>,
}

struct Entry {
    repl: StandbyReplicator,
    driver: String,
    last_heard: Instant,
    released: bool,
    run: Option<Value>,
}

pub struct StandbyHub {
    dir: PathBuf,
    workspace_for: Box<dyn Fn(&str) -> PathBuf + Send + Sync>,
    /// EndpointId → 节点名；只接受名册里已批准的节点
    allowed: Mutex<HashMap<PublicKey, String>>,
    entries: Mutex<HashMap<String, Entry>>,
    /// 本节点正在驱动的会话：不接收别人的批次
    driving: Mutex<std::collections::HashSet<String>>,
}

/// 会话 id 会拼进文件名，只允许安全字符，防止路径穿越。
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl StandbyHub {
    pub fn new(
        dir: &Path,
        workspace_for: impl Fn(&str) -> PathBuf + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            dir: dir.to_owned(),
            workspace_for: Box::new(workspace_for),
            allowed: Mutex::new(HashMap::new()),
            entries: Mutex::new(HashMap::new()),
            driving: Mutex::new(Default::default()),
        })
    }

    pub fn set_allowed(&self, peers: HashMap<PublicKey, String>) {
        *self.allowed.lock().unwrap() = peers;
    }

    pub fn views(&self) -> Vec<ReplicaView> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|(id, e)| ReplicaView {
                session_id: id.clone(),
                next_seq: e.repl.last_seq(),
                epoch: e.repl.current_epoch,
                driver: e.driver.clone(),
                quiet_for: e.last_heard.elapsed(),
                released: e.released,
                run: e.run.clone(),
            })
            .collect()
    }

    /// 被授予租约后成为 driver：写 EpochBarrier（新 epoch），不再当这个会话的热备。
    pub fn promote(&self, session_id: &str, new_epoch: Epoch, me: &str) -> Result<()> {
        let mut entries = self.entries.lock().unwrap();
        let mut entry = entries.remove(session_id).context("没有该会话的副本")?;
        let mut info = serde_json::Map::new();
        info.insert("driver".into(), me.into());
        info.insert("takeover_from".into(), entry.driver.clone().into());
        info.insert("from_seq".into(), entry.repl.last_seq().into());
        entry.repl.promote_with(new_epoch, info)?;
        self.driving.lock().unwrap().insert(session_id.to_owned());
        Ok(())
    }

    pub fn driving_sessions(&self) -> Vec<String> {
        self.driving.lock().unwrap().iter().cloned().collect()
    }

    /// 本节点上的 driver 结束（回合完成或进程退出）后，可以重新当热备。
    pub fn stop_driving(&self, session_id: &str) {
        self.driving.lock().unwrap().remove(session_id);
    }

    pub fn mark_released(&self, session_id: &str) {
        if let Some(e) = self.entries.lock().unwrap().get_mut(session_id) {
            e.released = true;
        }
    }

    /// 处理一条来自 driver 的连接，直到对方关闭。
    pub async fn serve(self: Arc<Self>, conn: iroh::endpoint::Connection) -> Result<()> {
        let remote = conn.remote_id();
        let Some(driver) = self.allowed.lock().unwrap().get(&remote).cloned() else {
            conn.close(1u32.into(), b"not in pool");
            bail!("拒绝未入池节点的复制连接：{remote}");
        };
        let mut first_hello = true;
        loop {
            let (mut send, mut recv) = match conn.accept_bi().await {
                Ok(s) => s,
                Err(_) => return Ok(()), // 对方关闭
            };
            let bytes = recv.read_to_end(MAX_MESSAGE).await?;
            let hub = self.clone();
            let driver = driver.clone();
            let first = first_hello;
            let msg: ReplMsg = match serde_json::from_slice(&bytes) {
                Ok(m) => m,
                Err(e) => {
                    let reply = ReplReply::err(format!("解析复制消息: {e}"));
                    send.write_all(&serde_json::to_vec(&reply)?).await?;
                    send.finish()?;
                    continue;
                }
            };
            if matches!(msg, ReplMsg::Hello { .. }) {
                first_hello = false;
            }
            let reply = tokio::task::spawn_blocking(move || {
                match hub.handle(&driver, msg, first) {
                    Ok(r) => r,
                    Err(e) => ReplReply::err(e),
                }
            })
            .await?;
            send.write_all(&serde_json::to_vec(&reply)?).await?;
            send.finish()?;
        }
    }

    fn handle(&self, driver: &str, msg: ReplMsg, first_hello: bool) -> Result<ReplReply> {
        let session_id = match &msg {
            ReplMsg::Hello { session_id, .. } | ReplMsg::Released { session_id, .. } => {
                session_id.clone()
            }
            ReplMsg::Batch { batch } => batch.session_id.clone(),
            ReplMsg::Fetch { session_id, .. } => session_id.clone(),
        };
        if !valid_session_id(&session_id) {
            bail!("非法会话 id：{session_id}");
        }
        if let ReplMsg::Fetch { seq, .. } = &msg {
            // 只读：从本机日志取一条记录给正在追平的节点（本机是上一个持有人）
            let log = crate::log_path(&self.dir, &session_id);
            let Ok(rp) = crate::session_log::replay(&log) else {
                return Ok(ReplReply::ok(0, 0));
            };
            if *seq >= rp.next_seq {
                return Ok(ReplReply::ok(rp.next_seq, rp.epoch));
            }
            let workspace = (self.workspace_for)(&session_id);
            let batch = build_batch(&log, *seq, &session_id, &workspace)?;
            return Ok(ReplReply { batch: Some(batch), ..ReplReply::ok(rp.next_seq, rp.epoch) });
        }
        if self.driving.lock().unwrap().contains(&session_id) {
            let rp = crate::session_log::replay(&crate::log_path(&self.dir, &session_id));
            let (next, epoch) = rp.map(|r| (r.next_seq, r.epoch)).unwrap_or((0, 0));
            let incoming = match &msg {
                ReplMsg::Hello { epoch, .. } | ReplMsg::Released { epoch, .. } => *epoch,
                ReplMsg::Batch { batch } => batch.epoch,
                ReplMsg::Fetch { .. } => 0,
            };
            if incoming <= epoch {
                bail!("拒收旧 epoch 批次：本节点正以 epoch {epoch} 驱动 {session_id}（seq {next}）");
            }
            // 对方更新：本机上一个回合的进程还没退干净，让对方稍后重试
            bail!("本节点仍在收尾 {session_id} 的上一个回合（epoch {epoch}），稍后重试");
        }
        let mut entries = self.entries.lock().unwrap();
        match msg {
            ReplMsg::Hello { run, .. } => {
                // 每次连接都从磁盘重建副本状态：本节点可能刚当过 driver、写过新记录
                let workspace = (self.workspace_for)(&session_id);
                std::fs::create_dir_all(&workspace)?;
                // 每条连接的第一个 Hello 从磁盘重建：本机可能刚当过 driver 或追平过；
                // 心跳 Hello 沿用内存状态
                let repl = match entries.remove(&session_id) {
                    Some(e) if e.driver == driver && !first_hello => e.repl,
                    _ => StandbyReplicator::new(&self.dir, &session_id, &self.dir, &workspace)?,
                };
                let next = repl.last_seq();
                let epoch = repl.current_epoch;
                entries.insert(
                    session_id,
                    Entry {
                        repl,
                        driver: driver.to_owned(),
                        last_heard: Instant::now(),
                        released: false,
                        run,
                    },
                );
                Ok(ReplReply::ok(next, epoch))
            }
            ReplMsg::Batch { batch } => {
                let entry = entries
                    .get_mut(&session_id)
                    .context("先发 Hello 再发批次")?;
                entry.last_heard = Instant::now();
                entry.released = false;
                if batch.run.is_some() {
                    entry.run = batch.run.clone();
                }
                let applied = entry.repl.apply(&batch)?;
                let epoch = entry.repl.current_epoch;
                Ok(match applied {
                    Applied::Appended { next } | Applied::Duplicate { next } | Applied::Gap { next } => {
                        ReplReply::ok(next, epoch)
                    }
                    Applied::Forked { fork_session, next } => {
                        eprintln!(
                            "jita repl: {session_id} 本地有未推送的旧提交，已另存为分叉会话 {fork_session}"
                        );
                        ReplReply { forked: Some(fork_session), ..ReplReply::ok(next, epoch) }
                    }
                })
            }
            ReplMsg::Released { .. } => {
                let (next, epoch) = match entries.get_mut(&session_id) {
                    Some(e) => {
                        e.released = true;
                        e.last_heard = Instant::now();
                        (e.repl.last_seq(), e.repl.current_epoch)
                    }
                    None => (0, 0),
                };
                Ok(ReplReply::ok(next, epoch))
            }
            ReplMsg::Fetch { .. } => unreachable!("Fetch 已在上面处理"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::Checkpointer;
    use crate::session_log::SessionLog;
    use jita_protocol::{RecordKind, SideEffectClass};
    use serde_json::json;

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "jita-live-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn append(log: &mut SessionLog, i: usize, tree: Option<String>) {
        log.append(RecordKind::ToolResult, json!({ "i": i }), |r| {
            r.intent_key = Some(format!("k{i}"));
            r.side_effect = Some(SideEffectClass::Internal);
            r.workspace = tree;
        })
        .unwrap();
    }

    async fn wait_until(mut f: impl FnMut() -> bool) {
        for _ in 0..500 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("等待超时");
    }

    /// 两个真实 iroh endpoint（本机直连）：driver 边写边推，热备每个 seq 都与
    /// driver 逐字节一致；ack 推进；Released 后热备标记空闲；未入池节点被拒。
    #[tokio::test]
    async fn m2_live_push_keeps_standby_byte_identical_and_acks() {
        unsafe { std::env::set_var("JITA_IROH_LOCAL", "1") };
        let root = tmp("push");
        let (ddir, sdir, dws) = (root.join("d"), root.join("s"), root.join("dws"));
        std::fs::create_dir_all(&dws).unwrap();
        std::fs::create_dir_all(&sdir).unwrap();
        let cp = Checkpointer::new(&dws, &ddir).unwrap();
        let dlog = crate::log_path(&ddir, "s1");
        let (mut log, _) = SessionLog::open(&dlog, "s1", 2).unwrap();

        let (driver_sk, standby_sk) = ([11u8; 32], [12u8; 32]);
        let standby_ep = bind_listener(standby_sk, vec![LIVE_ALPN.to_vec()]).await.unwrap();
        let sws = sdir.join("ws");
        let hub = StandbyHub::new(&sdir, {
            let sws = sws.clone();
            move |_| sws.clone()
        });
        let driver_id = SecretKey::from_bytes(&driver_sk).public();
        hub.set_allowed([(driver_id, "mac".to_owned())].into_iter().collect());
        let accept = tokio::spawn({
            let ep = standby_ep.clone();
            let hub = hub.clone();
            async move {
                while let Some(inc) = ep.accept().await {
                    if let Ok(conn) = inc.await {
                        tokio::spawn(hub.clone().serve(conn));
                    }
                }
            }
        });

        let dialer = bind_dialer(driver_sk).await.unwrap();
        let peer = Peer { name: "pc".into(), addr: standby_ep.addr() };
        let pusher = Pusher::spawn(dialer, vec![peer], &dlog, "s1", &dws, Some(json!({"steps": 3})));
        let slog = crate::log_path(&sdir, "s1");
        for i in 0..6 {
            let tree = (i % 2 == 1).then(|| {
                std::fs::write(dws.join(format!("f{i}.txt")), format!("v{i}")).unwrap();
                cp.snapshot().unwrap()
            });
            append(&mut log, i, tree);
            let seq = log.next_seq() - 1;
            assert!(pusher.ack.wait_acked(seq, Duration::from_secs(10)).await, "seq {seq} 未确认");
            assert!(std::fs::read(&dlog).unwrap() == std::fs::read(&slog).unwrap(), "seq {seq} 不一致");
        }
        assert!(pusher.ack.peers_online());
        assert!(sws.join("f5.txt").exists(), "检查点文件应还原到热备工作区");
        let view = hub.views().into_iter().find(|v| v.session_id == "s1").unwrap();
        assert_eq!((view.driver.as_str(), view.epoch), ("mac", 2));
        assert_eq!(view.run, Some(json!({"steps": 3})));
        assert!(pusher.flush(Duration::from_secs(5)).await);
        pusher.finish(Some(2)).await;
        wait_until(|| hub.views().iter().any(|v| v.session_id == "s1" && v.released)).await;

        // 未入池节点：连接被拒，不产生副本
        let stranger = bind_dialer([13u8; 32]).await.unwrap();
        let mut other = SessionLog::open(&crate::log_path(&ddir, "s2"), "s2", 0).unwrap().0;
        append(&mut other, 0, None);
        let p2 = Pusher::spawn(
            stranger,
            vec![Peer { name: "pc".into(), addr: standby_ep.addr() }],
            &crate::log_path(&ddir, "s2"),
            "s2",
            &dws,
            None,
        );
        assert!(!p2.ack.wait_acked(0, Duration::from_millis(1500)).await || !p2.ack.peers_online());
        assert!(!crate::log_path(&sdir, "s2").exists(), "未入池节点不能写入副本");
        p2.finish(None).await;

        accept.abort();
        standby_ep.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 旧 driver 回来：本地有没推出去的旧 epoch 提交。新 driver 推过来时，从
    /// 自己 epoch 的第一条记录重发，旧副本在分叉点另存为分叉会话，然后追平。
    #[tokio::test]
    async fn m3_returning_old_driver_forks_unpushed_commits_then_catches_up() {
        unsafe { std::env::set_var("JITA_IROH_LOCAL", "1") };
        let root = tmp("fork");
        let (mac, pc, ws) = (root.join("mac"), root.join("pc"), root.join("ws"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&mac).unwrap();
        // 公共历史：epoch 3 的 3 条记录，两边都有
        let mac_log = crate::log_path(&mac, "s1");
        let (mut ml, _) = SessionLog::open(&mac_log, "s1", 3).unwrap();
        for i in 0..3 {
            append(&mut ml, i, None);
        }
        std::fs::create_dir_all(&pc).unwrap();
        let pc_log = crate::log_path(&pc, "s1");
        std::fs::copy(&mac_log, &pc_log).unwrap();
        // mac 断网后又写了 2 条，没推出去
        append(&mut ml, 3, None);
        append(&mut ml, 4, None);
        let mac_before = std::fs::read(&mac_log).unwrap();
        drop(ml);
        // pc 接管：epoch 4，再写 1 条
        let (mut pl, _) = SessionLog::open(&pc_log, "s1", 3).unwrap();
        pl.set_epoch(4).unwrap();
        append(&mut pl, 100, None);
        drop(pl);

        let (mac_sk, pc_sk) = ([21u8; 32], [22u8; 32]);
        let mac_ep = bind_listener(mac_sk, vec![LIVE_ALPN.to_vec()]).await.unwrap();
        let hub = StandbyHub::new(&mac, {
            let ws = ws.clone();
            move |_| ws.clone()
        });
        hub.set_allowed([(SecretKey::from_bytes(&pc_sk).public(), "pc".to_owned())].into_iter().collect());
        let accept = tokio::spawn({
            let ep = mac_ep.clone();
            let hub = hub.clone();
            async move {
                while let Some(inc) = ep.accept().await {
                    if let Ok(conn) = inc.await {
                        tokio::spawn(hub.clone().serve(conn));
                    }
                }
            }
        });
        let pusher = Pusher::spawn(
            bind_dialer(pc_sk).await.unwrap(),
            vec![Peer { name: "mac".into(), addr: mac_ep.addr() }],
            &pc_log,
            "s1",
            &ws,
            None,
        );
        let total = crate::session_log::replay(&pc_log).unwrap().next_seq;
        assert!(pusher.ack.wait_acked(total - 1, Duration::from_secs(10)).await);
        assert!(
            std::fs::read(&pc_log).unwrap() == std::fs::read(&mac_log).unwrap(),
            "旧 driver 应追平到新 driver 的历史"
        );
        let fork = crate::log_path(&mac, "s1-fork3");
        assert!(std::fs::read(&fork).unwrap() == mac_before, "未推送的旧提交应完整保留在分叉会话里");
        pusher.finish(None).await;
        accept.abort();
        mac_ep.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 开始回合前追平：落后且有未推送旧提交的节点向上一个持有人逐条拉取，
    /// 分叉点上另存分叉会话，最后与持有人逐字节一致。
    #[tokio::test]
    async fn m3_catch_up_from_previous_holder_before_driving() {
        unsafe { std::env::set_var("JITA_IROH_LOCAL", "1") };
        let root = tmp("catch");
        let (mac, pc, ws) = (root.join("mac"), root.join("pc"), root.join("ws"));
        for d in [&mac, &pc, &ws] {
            std::fs::create_dir_all(d).unwrap();
        }
        let mac_log = crate::log_path(&mac, "s1");
        let (mut ml, _) = SessionLog::open(&mac_log, "s1", 1).unwrap();
        for i in 0..4 {
            append(&mut ml, i, None);
        }
        let pc_log = crate::log_path(&pc, "s1");
        std::fs::copy(&mac_log, &pc_log).unwrap();
        append(&mut ml, 4, None); // 没推出去
        let mac_before = std::fs::read(&mac_log).unwrap();
        drop(ml);
        let (mut pl, _) = SessionLog::open(&pc_log, "s1", 1).unwrap();
        pl.set_epoch(2).unwrap();
        for i in 10..13 {
            append(&mut pl, i, None);
        }
        drop(pl);

        let (mac_sk, pc_sk) = ([41u8; 32], [42u8; 32]);
        let pc_ep = bind_listener(pc_sk, vec![LIVE_ALPN.to_vec()]).await.unwrap();
        let hub = StandbyHub::new(&pc, {
            let ws = ws.clone();
            move |_| ws.clone()
        });
        hub.set_allowed([(SecretKey::from_bytes(&mac_sk).public(), "mac".to_owned())].into_iter().collect());
        let accept = tokio::spawn({
            let ep = pc_ep.clone();
            let hub = hub.clone();
            async move {
                while let Some(inc) = ep.accept().await {
                    if let Ok(conn) = inc.await {
                        tokio::spawn(hub.clone().serve(conn));
                    }
                }
            }
        });
        let dialer = bind_dialer(mac_sk).await.unwrap();
        let peer = Peer { name: "pc".into(), addr: pc_ep.addr() };
        let (next, forked) = catch_up(&dialer, &peer, &mac, "s1", &ws).await.unwrap();
        assert_eq!(next, crate::session_log::replay(&pc_log).unwrap().next_seq);
        assert_eq!(forked.as_deref(), Some("s1-fork4"));
        assert!(std::fs::read(&mac_log).unwrap() == std::fs::read(&pc_log).unwrap(), "应与上一个持有人一致");
        assert!(std::fs::read(crate::log_path(&mac, "s1-fork4")).unwrap() == mac_before);
        // 再追一次：已一致，什么都不变
        let (again, f2) = catch_up(&dialer, &peer, &mac, "s1", &ws).await.unwrap();
        assert_eq!((again, f2), (next, None));
        dialer.close().await;
        accept.abort();
        pc_ep.close().await;
        let _ = std::fs::remove_dir_all(&root);
    }
}
