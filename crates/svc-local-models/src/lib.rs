//! M6 端侧模型服务（docs/06）。
//!
//! 端侧辅助模型（语音转文字 / 文字转语音 / AI 绘图）不属于某个会话，而是池里的
//! 公共服务：哪台机器能跑就放在哪台，所有会话都能调用。
//!
//! - 节点入池时上报硬件（显卡/显存）与能跑的模型，写进名册；
//! - 模型文件按内容寻址（SHA-256），第一次用时从已有节点经 iroh 点对点拉取，
//!   本地缓存、不进检查点；
//! - 显存调度：请求排队，闲置一段时间自动卸载；
//! - 每个容器里提供仿 OpenAI 格式的本地接口（`/v1/audio/transcriptions`、
//!   `/v1/audio/speech`、`/v1/images/generations`、`/v1/models`），请求先到
//!   本机 harnessd，再经 iroh 转发给装了该模型的节点。会话跑在 mac 上也能用
//!   pc 的显卡；
//! - 装模型的节点掉线就换一台有能力的节点重试，都没有就报错给 agent；
//! - 推理后端用现成的（whisper.cpp / Piper / stable-diffusion.cpp 等），
//!   这一层不要求 Rust，harnessd 只负责启动、停止和转发 —— 这里用可注入的
//!   `ModelTransport`，`StubTransport` 生成本地占位输出。
//!
//! 模型调用不改变状态、不涉及外部操作，属于「内部操作」，重做没有代价；
//! 生成的图片/音频写进工作区，随快照同步。

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use iroh::{Endpoint, EndpointAddr};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

pub const MODEL_ALPN: &[u8] = b"jita/models/1";
pub const INFER_ALPN: &[u8] = b"jita/infer/1";
pub const MAX_MODEL_BYTES: usize = 256 * 1024 * 1024;
/// 生成的图片/音频超过这个大小跳过，规则照旧（docs/02）
pub const MAX_OUTPUT_BYTES: usize = 50 * 1024 * 1024;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn content_hash(bytes: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(bytes)))
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    SpeechToText,
    TextToSpeech,
    ImageGeneration,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelDescriptor {
    pub id: String,
    pub kind: ModelKind,
    /// 模型文件内容寻址标识
    pub hash: String,
    pub size_bytes: u64,
    /// 加载所需显存
    pub vram_mb: u64,
    pub backend: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeCapabilities {
    pub node: String,
    pub gpu: Option<String>,
    pub vram_mb: u64,
    pub models: Vec<ModelDescriptor>,
}

// ---------------------------------------------------------------- 名册 / 缓存

/// 模型名册：节点能力 + 本机按内容寻址的模型缓存。
pub struct ModelRegistry {
    pub dir: PathBuf,
    pub nodes: BTreeMap<String, NodeCapabilities>,
}

impl ModelRegistry {
    pub fn new(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Self { dir: dir.to_owned(), nodes: BTreeMap::new() })
    }

    pub fn register(&mut self, capabilities: NodeCapabilities) {
        self.nodes.insert(capabilities.node.clone(), capabilities);
    }

    fn file_name(hash: &str) -> String {
        hash.replace(':', "_")
    }

    pub fn local_path(&self, hash: &str) -> PathBuf {
        self.dir.join(Self::file_name(hash))
    }

    /// 发布模型字节：先校验内容 hash，再写本地缓存。
    pub fn publish(&self, hash: &str, bytes: &[u8]) -> Result<PathBuf> {
        if content_hash(bytes) != hash {
            bail!("模型内容 hash 不匹配: 声明 {hash}，实际 {}", content_hash(bytes));
        }
        let path = self.local_path(hash);
        std::fs::write(&path, bytes)?;
        Ok(path)
    }

    pub fn has_local(&self, hash: &str) -> bool {
        self.local_path(hash).exists()
    }

    /// 本地缓存是否完整（内容 hash 校验，防止半截文件）
    pub fn verify_local(&self, hash: &str) -> Result<bool> {
        let path = self.local_path(hash);
        if !path.exists() {
            return Ok(false);
        }
        let bytes = std::fs::read(&path)?;
        Ok(content_hash(&bytes) == hash)
    }

    pub fn read_local(&self, hash: &str) -> Result<Vec<u8>> {
        std::fs::read(self.local_path(hash))
            .with_context(|| format!("本地没有模型 {hash}"))
    }

    /// 哪些节点声明了能跑该模型（内容寻址）
    pub fn providers_for(&self, hash: &str) -> Vec<String> {
        self.nodes
            .iter()
            .filter(|(_, c)| c.models.iter().any(|m| m.hash == hash))
            .map(|(n, _)| n.clone())
            .collect()
    }

    pub fn find_by_id(&self, id: &str) -> Result<ModelDescriptor> {
        self.nodes
            .values()
            .flat_map(|c| &c.models)
            .find(|m| m.id == id)
            .cloned()
            .with_context(|| format!("名册里没有模型 {id}"))
    }

    pub fn models(&self) -> Vec<ModelDescriptor> {
        let mut seen = BTreeSet::new();
        self.nodes
            .values()
            .flat_map(|c| &c.models)
            .filter(|m| seen.insert(m.hash.clone()))
            .cloned()
            .collect()
    }
}

// ---------------------------------------------------------------- 显存调度

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelRequest {
    pub id: String,
    pub model_hash: String,
    pub vram_mb: u64,
    pub kind: ModelKind,
    pub prompt: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScheduleEvent {
    Loaded(String),
    Evicted(String),
    StillQueued(String),
}

/// 消费级显卡一次只放得下一两个模型：请求排队，闲置一段时间自动卸载。
pub struct VramScheduler {
    pub capacity_mb: u64,
    pub used_mb: u64,
    /// model_hash -> (最后使用时间, 占用显存)
    pub loaded: BTreeMap<String, (Instant, u64)>,
    pub queue: VecDeque<ModelRequest>,
    pub idle_timeout: Duration,
}

impl VramScheduler {
    pub fn new(capacity_mb: u64, idle_timeout: Duration) -> Self {
        Self {
            capacity_mb,
            used_mb: 0,
            loaded: BTreeMap::new(),
            queue: VecDeque::new(),
            idle_timeout,
        }
    }

    pub fn submit(&mut self, request: ModelRequest) {
        self.queue.push_back(request);
    }

    pub fn tick(&mut self, now: Instant) -> Vec<ScheduleEvent> {
        let mut events = Vec::new();
        // 1) 卸载闲置模型
        let idle: Vec<String> = self
            .loaded
            .iter()
            .filter(|(_, (last, _))| now.duration_since(*last) >= self.idle_timeout)
            .map(|(h, _)| h.clone())
            .collect();
        for hash in idle {
            if let Some((_, vram)) = self.loaded.remove(&hash) {
                self.used_mb = self.used_mb.saturating_sub(vram);
                events.push(ScheduleEvent::Evicted(hash));
            }
        }
        // 2) 处理队列：显存够才加载，否则继续排队
        let mut remaining = VecDeque::new();
        while let Some(request) = self.queue.pop_front() {
            if let Some((last, vram)) = self.loaded.get_mut(&request.model_hash) {
                *last = now;
                let _ = vram;
                events.push(ScheduleEvent::Loaded(request.model_hash));
            } else if self.used_mb + request.vram_mb <= self.capacity_mb {
                self.used_mb += request.vram_mb;
                self.loaded
                    .insert(request.model_hash.clone(), (now, request.vram_mb));
                events.push(ScheduleEvent::Loaded(request.model_hash));
            } else {
                events.push(ScheduleEvent::StillQueued(request.id.clone()));
                remaining.push_back(request);
            }
        }
        self.queue = remaining;
        events
    }

    pub fn queued(&self) -> usize {
        self.queue.len()
    }
}

// ---------------------------------------------------------------- 推理传输

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelResponse {
    pub request_id: String,
    pub node: String,
    pub model_hash: String,
    /// 生成文件写进工作区，随快照同步
    pub output_path: String,
    pub output_hash: String,
    pub bytes: usize,
    pub note: String,
}

/// harnessd 转发层：容器请求 → 本机 harnessd → iroh → 装了该模型的节点。
/// 推理后端不要求 Rust，这里用可注入实现（本地占位输出）。
#[async_trait]
pub trait ModelTransport: Send + Sync {
    fn is_online(&self, node: &str) -> bool;
    async fn infer(&self, node: &str, request: &ModelRequest) -> Result<ModelResponse>;
}

/// 本地占位后端：生成确定性的输出字节，写进工作区并返回内容 hash。
pub struct StubTransport {
    pub workspace: PathBuf,
    pub online: BTreeSet<String>,
}

#[async_trait]
impl ModelTransport for StubTransport {
    fn is_online(&self, node: &str) -> bool {
        self.online.contains(node)
    }
    async fn infer(&self, node: &str, request: &ModelRequest) -> Result<ModelResponse> {
        let output = format!(
            "model={} kind={:?} prompt={} node={}\n",
            request.model_hash, request.kind, request.prompt, node
        );
        if output.len() > MAX_OUTPUT_BYTES {
            bail!("模型输出超过 50 MB，跳过");
        }
        let name = format!("model-output-{}.txt", request.id);
        std::fs::write(self.workspace.join(&name), output.as_bytes())?;
        Ok(ModelResponse {
            request_id: request.id.clone(),
            node: node.to_owned(),
            model_hash: request.model_hash.clone(),
            output_path: name,
            output_hash: content_hash(output.as_bytes()),
            bytes: output.len(),
            note: "stub backend".into(),
        })
    }
}

/// 经真实 iroh QUIC 把推理请求转发到目标节点。
pub struct IrohModelTransport {
    pub endpoint: Arc<Endpoint>,
    pub providers: BTreeMap<String, EndpointAddr>,
    pub online: BTreeSet<String>,
    pub workspace: PathBuf,
}

#[async_trait]
impl ModelTransport for IrohModelTransport {
    fn is_online(&self, node: &str) -> bool {
        self.online.contains(node) && self.providers.contains_key(node)
    }
    async fn infer(&self, node: &str, request: &ModelRequest) -> Result<ModelResponse> {
        let addr = self
            .providers
            .get(node)
            .with_context(|| format!("节点 {node} 没有 iroh 地址"))?
            .clone();
        let conn = self.endpoint.connect(addr, INFER_ALPN).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        let payload = serde_json::to_vec(request)?;
        send.write_all(&(payload.len() as u64).to_le_bytes()).await?;
        send.write_all(&payload).await?;
        send.finish()?;
        let data = recv.read_to_end(MAX_MODEL_BYTES).await?;
        // 请求方读完后显式关闭连接，服务端的 conn.closed() 才会返回，
        // 避免连接被提前 drop 让对端读到 "connection lost"。
        conn.close(0u32.into(), b"done");
        let mut response: ModelResponse = serde_json::from_slice(&data)?;
        // 输出落在请求方工作区，随快照同步
        let output = format!(
            "forwarded via iroh from {} for {}\n",
            response.node, request.id
        );
        std::fs::write(self.workspace.join(&response.output_path), output.as_bytes())?;
        response.output_hash = content_hash(output.as_bytes());
        response.bytes = output.len();
        Ok(response)
    }
}

/// 目标节点：接受推理请求，用本地后端执行并返回结果。
pub async fn serve_inference(endpoint: &Endpoint, count: usize) -> Result<Vec<ModelRequest>> {
    let mut received = Vec::new();
    for _ in 0..count {
        let incoming = endpoint.accept().await.context("iroh accept 结束")?;
        let conn = incoming.await?;
        let (mut send, mut recv) = conn.accept_bi().await?;
        let data = recv.read_to_end(MAX_MODEL_BYTES).await?;
        if data.len() < 8 {
            bail!("推理请求太短");
        }
        let len = u64::from_le_bytes(data[..8].try_into()?) as usize;
        let request: ModelRequest = serde_json::from_slice(&data[8..8 + len])?;
        let output = format!("served {} on node\n", request.id);
        let response = ModelResponse {
            request_id: request.id.clone(),
            node: "provider".into(),
            model_hash: request.model_hash.clone(),
            output_path: format!("model-output-{}.txt", request.id),
            output_hash: content_hash(output.as_bytes()),
            bytes: output.len(),
            note: "iroh provider".into(),
        };
        let bytes = serde_json::to_vec(&response)?;
        send.write_all(&bytes).await?;
        send.finish()?;
        conn.closed().await;
        received.push(request);
    }
    Ok(received)
}

// ---------------------------------------------------------------- 模型文件同步

/// 服务端：按内容寻址把模型字节经 iroh 大文件流发给请求的节点。
pub async fn serve_models(
    endpoint: &Endpoint,
    registry: &ModelRegistry,
    count: usize,
) -> Result<Vec<String>> {
    let mut served = Vec::new();
    for _ in 0..count {
        let incoming = endpoint.accept().await.context("iroh accept 结束")?;
        let conn = incoming.await?;
        let (mut send, mut recv) = conn.accept_bi().await?;
        let request = recv.read_to_end(1024).await?;
        let hash = String::from_utf8(request)?
            .trim()
            .to_owned();
        let bytes = registry.read_local(&hash)?;
        send.write_all(&(bytes.len() as u64).to_le_bytes()).await?;
        send.write_all(&bytes).await?;
        send.finish()?;
        conn.closed().await;
        served.push(hash);
    }
    Ok(served)
}

/// 客户端：从已有节点经 iroh 拉取模型，校验内容 hash 后写本地缓存。
pub async fn fetch_model(
    endpoint: &Endpoint,
    addr: EndpointAddr,
    registry: &ModelRegistry,
    hash: &str,
) -> Result<PathBuf> {
    let conn = endpoint.connect(addr, MODEL_ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(format!("{hash}\n").as_bytes()).await?;
    send.finish()?;
    let data = recv.read_to_end(MAX_MODEL_BYTES).await?;
    if data.len() < 8 {
        bail!("模型传输不完整");
    }
    let len = u64::from_le_bytes(data[..8].try_into()?) as usize;
    if data.len() < 8 + len {
        bail!("模型传输被截断");
    }
    let bytes = &data[8..8 + len];
    conn.close(0u32.into(), b"done");
    registry.publish(hash, bytes)?;
    Ok(registry.local_path(hash))
}

// ---------------------------------------------------------------- 网关 / 本地接口

pub struct ModelGateway {
    pub registry: ModelRegistry,
    pub scheduler: VramScheduler,
    pub transport: Arc<dyn ModelTransport>,
    pub workspace: PathBuf,
}

impl ModelGateway {
    pub fn new(
        registry: ModelRegistry,
        scheduler: VramScheduler,
        transport: Arc<dyn ModelTransport>,
        workspace: &Path,
    ) -> Self {
        Self { registry, scheduler, transport, workspace: workspace.to_owned() }
    }

    pub fn models_json(&self) -> Value {
        json!({
            "object": "list",
            "data": self.registry.models(),
        })
    }

    /// 容器里的请求：查名册 → 显存调度 → 转发到有该模型的节点；
    /// 节点掉线就换下一个，都没有就报错给 agent（docs/06）。
    pub async fn dispatch(&mut self, request: ModelRequest) -> Result<Value> {
        let providers = self.registry.providers_for(&request.model_hash);
        if providers.is_empty() {
            bail!("池里没有节点提供模型 {}", request.model_hash);
        }
        self.scheduler.submit(request.clone());
        let events = self.scheduler.tick(Instant::now());
        if !events.iter().any(|e| matches!(e, ScheduleEvent::Loaded(_))) {
            return Ok(json!({
                "queued": true,
                "reason": "显存不足，请求排队",
                "request_id": request.id,
                "queue_len": self.scheduler.queued(),
            }));
        }

        let mut last_error = None;
        for node in providers {
            if !self.transport.is_online(&node) {
                continue;
            }
            match self.transport.infer(&node, &request).await {
                Ok(response) => {
                    return Ok(json!({
                        "object": "model.output",
                        "request_id": response.request_id,
                        "node": response.node,
                        "model": response.model_hash,
                        "output_path": response.output_path,
                        "output_hash": response.output_hash,
                        "bytes": response.bytes,
                        "note": response.note,
                    }));
                }
                Err(e) => last_error = Some(format!("{node}: {e}")),
            }
        }
        bail!(
            "没有能接手的节点（模型 {}）：{}",
            request.model_hash,
            last_error.unwrap_or_else(|| "全部节点离线".into())
        )
    }
}

/// 容器里的本地接口（仿 OpenAI 格式），所有会话都能调用。
pub struct LocalModelEndpoint {
    pub addr: SocketAddr,
    pub gateway: Arc<Mutex<ModelGateway>>,
}

impl LocalModelEndpoint {
    pub async fn spawn(self) -> Result<tokio::task::JoinHandle<()>> {
        let listener = TcpListener::bind(self.addr).await?;
        Ok(tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let gateway = self.gateway.clone();
                        tokio::spawn(async move {
                            let _ = handle_http(stream, gateway).await;
                        });
                    }
                    Err(_) => break,
                }
            }
        }))
    }
}

async fn handle_http(mut stream: TcpStream, gateway: Arc<Mutex<ModelGateway>>) -> Result<()> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
    let content_length = head
        .lines()
        .find_map(|l| {
            l.strip_prefix("content-length:")
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let request_line = String::from_utf8_lossy(&buf[..header_end])
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let body = &buf[header_end..header_end + content_length];

    let (status, payload) = match (method, path) {
        ("GET", "/v1/models") => {
            let models = gateway.lock().await.models_json();
            ("200 OK", models)
        }
        ("POST", p) => {
            let kind = match p {
                "/v1/audio/transcriptions" => Some(ModelKind::SpeechToText),
                "/v1/audio/speech" => Some(ModelKind::TextToSpeech),
                "/v1/images/generations" => Some(ModelKind::ImageGeneration),
                _ => None,
            };
            match kind {
                None => ("404 Not Found", json!({"error": "unknown endpoint"})),
                Some(kind) => {
                    let value: Value = serde_json::from_slice(body)
                        .unwrap_or_else(|_| json!({}));
                    let model_id = value
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let prompt = value
                        .get("prompt")
                        .or_else(|| value.get("input"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    // 先取出模型描述符再释放锁，否则 match 期间 guard 未释放，
                    // 下面的 dispatch 再 lock 会自锁。
                    let found = { gateway.lock().await.registry.find_by_id(&model_id) };
                    match found {
                        Err(e) => ("400 Bad Request", json!({"error": e.to_string()})),
                        Ok(model) => {
                            let request = ModelRequest {
                                id: format!("req-{}", model.id),
                                model_hash: model.hash,
                                vram_mb: model.vram_mb,
                                kind,
                                prompt,
                            };
                            match gateway.lock().await.dispatch(request).await {
                                Ok(v) => ("200 OK", v),
                                Err(e) => ("503 Service Unavailable", json!({"error": e.to_string()})),
                            }
                        }
                    }
                }
            }
        }
        _ => ("404 Not Found", json!({"error": "not found"})),
    };
    let text = serde_json::to_string(&payload)?;
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(response.as_bytes()).await?;
    Ok(())
}

/// 验收用的轻量 HTTP 客户端（GET）
pub async fn http_get_json(addr: SocketAddr, path: &str) -> Result<Value> {
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let text = String::from_utf8(response)?;
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("{}");
    Ok(serde_json::from_str(body)?)
}

/// 客户端直连用的轻量 HTTP 请求（验收用）
pub async fn http_post_json(addr: SocketAddr, path: &str, body: &Value) -> Result<Value> {
    let mut stream = TcpStream::connect(addr).await?;
    let text = serde_json::to_string(body)?;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let text = String::from_utf8(response)?;
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("{}");
    Ok(serde_json::from_str(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(id: &str, hash: &str, vram: u64) -> ModelDescriptor {
        ModelDescriptor {
            id: id.into(),
            kind: ModelKind::ImageGeneration,
            hash: hash.into(),
            size_bytes: 0,
            vram_mb: vram,
            backend: "stable-diffusion.cpp".into(),
        }
    }

    #[test]
    fn m2_content_addressed_registry_and_capabilities() {
        let root = std::env::temp_dir().join(format!("jita-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut registry = ModelRegistry::new(&root).unwrap();
        let bytes = b"model weights v1";
        let hash = content_hash(bytes);
        registry.publish(&hash, bytes).unwrap();
        assert!(registry.verify_local(&hash).unwrap());
        assert!(!registry.verify_local("sha256:deadbeef").unwrap());

        registry.register(NodeCapabilities {
            node: "pc".into(),
            gpu: Some("RTX 4070".into()),
            vram_mb: 12288,
            models: vec![descriptor("sdxl", &hash, 6000)],
        });
        assert_eq!(registry.providers_for(&hash), vec!["pc"]);
        assert_eq!(registry.find_by_id("sdxl").unwrap().hash, hash);
        assert_eq!(registry.models().len(), 1);
        // 内容不符必须拒绝
        assert!(registry.publish(&hash, b"tampered").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn m2_vram_scheduler_queues_and_evicts_idle() {
        let mut scheduler = VramScheduler::new(8000, Duration::from_secs(60));
        let hash = "sha256:abc";
        scheduler.submit(ModelRequest {
            id: "r1".into(), model_hash: hash.into(), vram_mb: 6000,
            kind: ModelKind::ImageGeneration, prompt: "a cat".into(),
        });
        let t0 = Instant::now();
        let events = scheduler.tick(t0);
        assert!(events.contains(&ScheduleEvent::Loaded(hash.into())));
        assert_eq!(scheduler.used_mb, 6000);

        // 第二个模型显存不够 → 排队
        scheduler.submit(ModelRequest {
            id: "r2".into(), model_hash: "sha256:def".into(), vram_mb: 6000,
            kind: ModelKind::SpeechToText, prompt: "hi".into(),
        });
        let events = scheduler.tick(t0 + Duration::from_secs(1));
        assert!(events.contains(&ScheduleEvent::StillQueued("r2".into())));
        assert_eq!(scheduler.queued(), 1);

        // 闲置超时自动卸载，腾出显存
        let events = scheduler.tick(t0 + Duration::from_secs(120));
        assert!(events.contains(&ScheduleEvent::Evicted(hash.into())));
        assert_eq!(
            scheduler.used_mb, 6000,
            "闲置模型卸载后，同一 tick 应加载排队的请求并占用显存"
        );
        assert_eq!(scheduler.queued(), 0, "卸载后排队的请求应被加载");
        assert!(events.iter().any(|e| matches!(e, ScheduleEvent::Loaded(h) if h == "sha256:def")));
    }
}
