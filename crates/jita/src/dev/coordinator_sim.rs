//! `jita dev coordinator-sim`：本地模拟 coordinator（文档 13 阶段 4）。
//!
//! 用同一份 `jita_arbiter`（LeaseArbiter / CoordinatorPool）与
//! `jita_protocol::coordinator` 契约实现 HTTP 服务，**不依赖 Cloudflare、
//! node、wrangler**。支持故障注入：断网（fail-after）、重启（state 文件）、
//! 返回错误、时钟偏移（clock-skew-ms）。

use anyhow::Result;
use jita_arbiter::coordinator_pool::CoordinatorPool;
use jita_arbiter::{LeaseArbiter, LeaseState};
use jita_protocol::coordinator::{
    AUTH_HEADER, ApproveRequest, Auth, CoordinatorPath, HealthReply, JoinReply, JoinRequest,
    PoolAction, PoolInitReply, PoolInitRequest, RenewReply, RenewRequest,
    ReportRequest, RevokeRequest, SessionAction, StatusReply, VerifyAuthReply, parse_path,
    verify_auth,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Method as HttpMethod, Request, Response, Server};

#[derive(Clone, Debug)]
pub struct SimOptions {
    pub port: u16,
    pub setup_token: String,
    pub state: Option<PathBuf>,
    /// 处理这么多次请求后一律返回 503（模拟 coordinator 不可达）
    pub fail_after: Option<usize>,
    /// 服务端时钟相对真实时钟的偏移（模拟设备时钟不准）
    pub clock_skew_ms: i64,
    /// 模拟 DO alarm（自动替补）；关闭时只能经 `/handover` 手动触发
    pub alarm: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SimState {
    pool: CoordinatorPool,
    leases: BTreeMap<String, LeaseState>,
    requests: usize,
}

impl SimState {
    fn load(options: &SimOptions) -> Self {
        if let Some(path) = &options.state {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(state) = serde_json::from_str::<SimState>(&text) {
                    return state;
                }
            }
        }
        Self {
            pool: CoordinatorPool::new(),
            leases: BTreeMap::new(),
            requests: 0,
        }
    }

    fn persist(&self, path: Option<&Path>) {
        if let Some(path) = path {
            let _ = std::fs::write(path, serde_json::to_string(self).unwrap_or_default());
        }
    }
}

fn now_ms(options: &SimOptions) -> u64 {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    (ms + options.clock_skew_ms).max(0) as u64
}

pub fn run(options: &SimOptions) -> Result<()> {
    let server = Server::http(("127.0.0.1", options.port))
        .map_err(|e| anyhow::anyhow!("启动模拟 coordinator 失败: {e}"))?;
    let state = Arc::new(Mutex::new(SimState::load(options)));
    println!(
        "{}",
        serde_json::json!({
            "sim": "ready",
            "port": options.port,
            "clock_skew_ms": options.clock_skew_ms,
            "fail_after": options.fail_after,
            "state": options.state.as_ref().map(|p| p.display().to_string()),
        })
    );
    use std::io::Write as _;
    std::io::stdout().flush()?;

    if options.alarm {
        // 与 SessionDo::alarm 相同：过期且运行中的租约原子地交给副本最新的热备；
        // 空闲会话和没有热备时什么都不做。
        let shared = state.clone();
        let opts = options.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let at = now_ms(&opts);
                let mut guard = shared.lock().unwrap();
                let mut changed = false;
                for lease in guard.leases.values_mut() {
                    let mut arb = LeaseArbiter::from_state(lease.clone());
                    if let Ok(h) = arb.handover(at) {
                        eprintln!(
                            "{}",
                            serde_json::json!({
                                "failover": true, "session": h.session_id, "from": h.from,
                                "to": h.to, "new_epoch": h.new_epoch, "from_seq": h.from_seq,
                            })
                        );
                        *lease = arb.state().clone();
                        changed = true;
                    }
                }
                if changed {
                    guard.persist(opts.state.as_deref());
                }
            }
        });
    }

    for mut request in server.incoming_requests() {
        let (code, body) = handle(&mut request, &state, options);
        let response = Response::from_string(body)
            .with_status_code(code)
            .with_header(
                Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap(),
            );
        let _ = request.respond(response);
        // 每个请求后落盘，模拟 DO 持久化；重启进程可恢复
        state.lock().unwrap().persist(options.state.as_deref());
    }
    Ok(())
}

fn method_str(m: &HttpMethod) -> &'static str {
    match m {
        HttpMethod::Get => "GET",
        HttpMethod::Post => "POST",
        HttpMethod::Put => "PUT",
        HttpMethod::Delete => "DELETE",
        HttpMethod::Head => "HEAD",
        HttpMethod::Options => "OPTIONS",
        HttpMethod::Patch => "PATCH",
        HttpMethod::Connect => "CONNECT",
        HttpMethod::Trace => "TRACE",
        _ => "OTHER",
    }
}

fn read_body(req: &mut Request) -> String {
    let mut buf = String::new();
    let _ = req.as_reader().read_to_string(&mut buf);
    buf
}

fn authenticate(
    req: &Request,
    state: &mut SimState,
    at: u64,
    method: &str,
    path: &str,
) -> Result<(), String> {
    let raw = req
        .headers()
        .iter()
        .find(|h| h.field.equiv(AUTH_HEADER))
        .map(|h| h.value.as_str().to_owned())
        .ok_or_else(|| "缺少 x-jita-auth".to_owned())?;
    let auth: Auth = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let pk = state
        .pool
        .verify_auth(&auth.node, &auth.nonce, auth.ts, at)
        .map_err(|e| e.to_string())?;
    verify_auth(&auth, method, path, at, &pk).map_err(|e| e.to_string())
}

fn handle(req: &mut Request, shared: &Arc<Mutex<SimState>>, options: &SimOptions) -> (u16, String) {
    let at = now_ms(options);
    let path = req.url().to_owned();
    let method = method_str(req.method());
    let mut guard = shared.lock().unwrap();
    let state = &mut *guard;
    state.requests += 1;
    if let Some(n) = options.fail_after {
        if state.requests > n {
            return (503, serde_json::json!({"error": "coordinator 不可用（故障注入）"}).to_string());
        }
    }

    let parsed = match parse_path(&path) {
        Some(p) => p,
        None => return (404, serde_json::json!({"error": "未知路径"}).to_string()),
    };

    let out = match parsed {
        CoordinatorPath::Health => serde_json::to_value(HealthReply::new(at)).unwrap(),
        CoordinatorPath::Pool { action } => {
            if action.is_internal() {
                return (404, serde_json::json!({"error": "未知路径"}).to_string());
            }
            if action.requires_auth() {
                if let Err(e) = authenticate(req, state, at, method, &path) {
                    return (401, serde_json::json!({"ok": false, "error": e}).to_string());
                }
            }
            let body = read_body(req);
            match action {
                PoolAction::Health => serde_json::to_value(HealthReply::new(at)).unwrap(),
                PoolAction::Init => {
                    let b: PoolInitRequest = serde_json::from_str(&body).unwrap_or_default();
                    serde_json::to_value(match state.pool.init(&options.setup_token, &b, at) {
                        Ok(r) => r,
                        Err(e) => PoolInitReply {
                            ok: false,
                            pool_id: String::new(),
                            error: Some(e.to_string()),
                        },
                    })
                    .unwrap()
                }
                PoolAction::Join => {
                    let b: JoinRequest = serde_json::from_str(&body).unwrap_or_default();
                    serde_json::to_value(match state.pool.join(&b.node, &b.public_key) {
                        Ok(code) => JoinReply { ok: true, code, error: None },
                        Err(e) => JoinReply {
                            ok: false,
                            code: String::new(),
                            error: Some(e.to_string()),
                        },
                    })
                    .unwrap()
                }
                PoolAction::Approve => {
                    let b: ApproveRequest = serde_json::from_str(&body).unwrap_or_default();
                    serde_json::json!({"ok": state.pool.approve(&b.code).is_ok()})
                }
                PoolAction::Revoke => {
                    let b: RevokeRequest = serde_json::from_str(&body).unwrap_or_default();
                    serde_json::json!({"ok": state.pool.revoke(&b.node).is_ok()})
                }
                PoolAction::Nodes => serde_json::to_value(state.pool.nodes()).unwrap(),
                PoolAction::VerifyAuth => {
                    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
                    let reply = if parts.len() == 5 {
                        match parts[4].parse::<u64>() {
                            Ok(ts) => match state.pool.verify_auth(parts[2], parts[3], ts, at) {
                                Ok(public_key) => VerifyAuthReply {
                                    ok: true,
                                    public_key,
                                    error: None,
                                },
                                Err(e) => VerifyAuthReply {
                                    ok: false,
                                    public_key: String::new(),
                                    error: Some(e.to_string()),
                                },
                            },
                            Err(_) => VerifyAuthReply {
                                ok: false,
                                public_key: String::new(),
                                error: Some("ts 非法".into()),
                            },
                        }
                    } else {
                        VerifyAuthReply {
                            ok: false,
                            public_key: String::new(),
                            error: Some("verify-auth 路径缺少参数".into()),
                        }
                    };
                    serde_json::to_value(reply).unwrap()
                }
            }
        }
        CoordinatorPath::Session { id, action } => {
            if let Err(e) = authenticate(req, state, at, method, &path) {
                return (401, serde_json::json!({"ok": false, "error": e}).to_string());
            }
            let mut arb = match state.leases.get(&id) {
                Some(s) => LeaseArbiter::from_state(s.clone()),
                None => LeaseArbiter::new(&id, "bootstrap", 0, at),
            };
            let body = read_body(req);
            let out = match action {
                SessionAction::Renew => {
                    let b: RenewRequest = serde_json::from_str(&body).unwrap_or_default();
                    let reply = match arb.claim(&b.node, b.epoch, at) {
                        Ok(()) => RenewReply {
                            ok: true,
                            epoch: arb.epoch(),
                            error: None,
                        },
                        Err(e) => RenewReply {
                            ok: false,
                            epoch: arb.epoch(),
                            error: Some(e.to_string()),
                        },
                    };
                    serde_json::to_value(reply).unwrap()
                }
                SessionAction::Report => {
                    let b: ReportRequest = serde_json::from_str(&body).unwrap_or_default();
                    arb.report_replica(&b.node, b.seq);
                    serde_json::json!({"ok": true, "epoch": arb.epoch()})
                }
                SessionAction::Release => {
                    let b: RenewRequest = serde_json::from_str(&body).unwrap_or_default();
                    match arb.release(&b.node, b.epoch) {
                        Ok(()) => serde_json::json!({"ok": true, "epoch": arb.epoch()}),
                        Err(e) => serde_json::json!({
                            "ok": false, "epoch": arb.epoch(), "error": e.to_string()
                        }),
                    }
                }
                SessionAction::Handover => match arb.handover(at) {
                    Ok(h) => serde_json::json!({
                        "ok": true, "from": h.from, "to": h.to,
                        "old_epoch": h.old_epoch, "new_epoch": h.new_epoch,
                    }),
                    Err(e) => serde_json::json!({"ok": false, "error": e.to_string()}),
                },
                SessionAction::Status => serde_json::to_value(StatusReply {
                    session_id: arb.state().session_id.clone(),
                    holder: arb.holder().to_owned(),
                    epoch: arb.epoch(),
                    replica_seq: arb.state().replica_seq.clone(),
                    active: arb.active(),
                })
                .unwrap(),
            };
            state.leases.insert(id, arb.state().clone());
            out
        }
    };
    (200, out.to_string())
}
