//! coordinator 的 Cloudflare Worker 入口（文档 01/02、13）。
//!
//! - `#[event(fetch)]` 用 `jita_protocol::coordinator::parse_path` 把
//!   **session id 与动作分开**，按 id 路由到对应 SessionDO，原路径转发给 DO；
//! - SessionDO 只存「谁能写」：租约、epoch、各节点副本 seq，不存会话内容；
//! - 租约时间一律用 coordinator 服务端时钟（DO 里 `Date::now()`），
//!   请求体不接受调用方的 `now_ms`（`RenewRequest` 带 deny_unknown_fields）；
//! - alarm() 在租约过期后触发唯一的原子步骤 epoch+1 换持有人；
//! - 仲裁逻辑直接复用 `jita_arbiter::LeaseArbiter`（同一套语义，本地故障注入已验证）。

use jita_arbiter::coordinator_pool::CoordinatorPool;
use jita_arbiter::{DO_RESTART_GRACE_MS, LEASE_TTL_MS, LeaseArbiter, LeaseState};
use jita_protocol::coordinator::{
    AUTH_HEADER, ApproveRequest, Auth, CoordinatorPath, HealthReply, JoinReply, JoinRequest,
    PoolAction, PoolInitReply, PoolInitRequest, RevokeRequest, RenewReply, RenewRequest,
    ReportRequest, SessionAction, StatusReply, VerifyAuthReply, parse_path, verify_auth,
};
use jita_protocol::Epoch;
use serde_json::json;
use worker::*;

const SESSION_DO: &str = "SESSION_DO";
const POOL_DO: &str = "POOL_DO";
const SETUP_TOKEN_SECRET: &str = "SETUP_TOKEN";

fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}

#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let path = req.path();
    match parse_path(&path) {
        Some(CoordinatorPath::Health) => Response::from_json(&HealthReply::new(now_ms())),
        Some(CoordinatorPath::Session { id, .. }) => {
            // 会话动作必须带签名：入口查 PoolDO 名册 + nonce，再用名册公钥验签。
            // 不读 body，原请求直接转发给 SessionDO（body 完整性由 TLS 保证）。
            if !authorized(&req, &env).await? {
                return Response::error("未授权：节点不在名册、签名错误或请求重放", 401);
            }
            let namespace = env.durable_object(SESSION_DO)?;
            let stub = namespace.id_from_name(&id)?.get_stub()?;
            // 转发原请求：DO 里再次 parse_path 得到动作，不会把动作吞进 id
            stub.fetch_with_request(req).await
        }
        Some(CoordinatorPath::Pool { action }) => {
            // verify-auth 是入口调 PoolDO 的内部接口，不允许外部直达
            if action.is_internal() {
                return Response::error("未知路径", 404);
            }
            // approve / revoke / nodes 必须由名册里已批准的节点签名，
            // 否则任何人 join 后自己 approve 就能进池（真实环境实测确认过）
            if action.requires_auth() && !authorized(&req, &env).await? {
                return Response::error("未授权：节点不在名册、签名错误或请求重放", 401);
            }
            let namespace = env.durable_object(POOL_DO)?;
            let stub = namespace.id_from_name("pool")?.get_stub()?;
            stub.fetch_with_request(req).await
        }
        None => Response::error("未知路径：应为 /health、/s/{id}[/{action}]、/pool/{action}", 404),
    }
}

/// 签名规范见 `jita_protocol::coordinator`：覆盖 method + path + ts + nonce。
async fn authorized(req: &Request, env: &Env) -> Result<bool> {
    let Some(raw) = req.headers().get(AUTH_HEADER)? else {
        return Ok(false);
    };
    let Ok(auth) = serde_json::from_str::<Auth>(&raw) else {
        return Ok(false);
    };
    let namespace = env.durable_object(POOL_DO)?;
    let stub = namespace.id_from_name("pool")?.get_stub()?;
    let url = format!(
        "https://pool/pool/verify-auth/{}/{}/{}",
        auth.node, auth.nonce, auth.ts
    );
    let mut resp = stub.fetch_with_str(&url).await?;
    if resp.status_code() != 200 {
        return Ok(false);
    }
    let reply: VerifyAuthReply = resp.json().await?;
    if !reply.ok {
        return Ok(false);
    }
    let method = format!("{:?}", req.method()).to_uppercase();
    Ok(verify_auth(&auth, &method, &req.path(), now_ms(), &reply.public_key).is_ok())
}

/// 每个会话一个 SessionDO：租约与 epoch、各节点副本 seq。
#[durable_object]
pub struct SessionDo {
    state: State,
    #[allow(dead_code)]
    env: Env,
}

impl SessionDo {
    /// DO 内存不缓存状态：每次请求都从持久化读回来重建仲裁器。
    /// 没有状态时用路径里的真实 session id 初始化（旧实现写死 "unknown"）。
    async fn load(&self, session_id: &str, at_ms: u64) -> Result<LeaseArbiter> {
        let stored: Option<LeaseState> = self.state.storage().get("lease").await?;
        Ok(match stored {
            Some(s) => LeaseArbiter::from_state(s),
            None => LeaseArbiter::new(session_id, "bootstrap", 0, at_ms),
        })
    }

    async fn save(&self, arb: &LeaseArbiter, at_ms: u64) -> Result<()> {
        self.state.storage().put("lease", arb.state()).await?;
        // 每次续约/交接后重设 alarm（TTL + DO 重启宽限）。
        // 注意：workers-rs 的 `set_alarm(i64)` 把整数当作「距现在的毫秒偏移」，
        // 不是绝对时间戳。旧代码传绝对时间，alarm 被排到约 56 年后、永不触发——
        // 真实 Cloudflare 冒烟才暴露（本地模拟不经过 DO alarm）。这里换算成偏移。
        let deadline_ms = at_ms + LEASE_TTL_MS + DO_RESTART_GRACE_MS;
        let offset_ms = deadline_ms.saturating_sub(now_ms());
        self.state
            .storage()
            .set_alarm(std::time::Duration::from_millis(offset_ms))
            .await?;
        Ok(())
    }

    /// 交接事件写进 DO 的 SQLite 表（文档 02「唯一的原子步骤」留痕）。
    fn record_handover(&self, epoch: Epoch, from: &str, to: &str, at_ms: u64) -> Result<()> {
        self.state.storage().sql().exec(
            "INSERT INTO handover_events (epoch, from_node, to_node, at_ms) \
             VALUES (?, ?, ?, ?)",
            vec![
                SqlStorageValue::Integer(epoch as i64),
                SqlStorageValue::String(from.to_owned()),
                SqlStorageValue::String(to.to_owned()),
                SqlStorageValue::Integer(at_ms as i64),
            ],
        )?;
        Ok(())
    }
}

impl DurableObject for SessionDo {
    fn new(state: State, env: Env) -> Self {
        // workers-rs 0.9 的 DO SQLite 存储可用（文档 08 的未决项）。
        let _ = state.storage().sql().exec(
            "CREATE TABLE IF NOT EXISTS handover_events \
             (epoch INTEGER, from_node TEXT, to_node TEXT, at_ms INTEGER)",
            None,
        );
        Self { state, env }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let path = req.path();
        let Some(CoordinatorPath::Session { id, action }) = parse_path(&path) else {
            return Response::error("DO 只接受 /s/{id}[/{action}]", 404);
        };
        let at = now_ms(); // 服务端时钟，不信调用方
        let mut arb = self.load(&id, at).await?;
        let out = match action {
            SessionAction::Renew => {
                let body: RenewRequest = req.json().await?;
                let before = (arb.holder().to_owned(), arb.epoch());
                let reply = match arb.claim(&body.node, body.epoch, at) {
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
                // 空闲会话被另一台节点接手也是一次交接，留痕
                if reply.ok && before.0 != arb.holder() && before.0 != "bootstrap" {
                    self.record_handover(arb.epoch(), &before.0, arb.holder(), at)?;
                }
                self.save(&arb, at).await?;
                serde_json::to_value(reply).unwrap_or(json!({"ok": false}))
            }
            SessionAction::Release => {
                let body: RenewRequest = req.json().await?;
                match arb.release(&body.node, body.epoch) {
                    Ok(()) => {
                        // 空闲会话不需要 alarm：只存状态，不重设
                        self.state.storage().put("lease", arb.state()).await?;
                        json!({"ok": true, "epoch": arb.epoch()})
                    }
                    Err(e) => json!({"ok": false, "epoch": arb.epoch(), "error": e.to_string()}),
                }
            }
            SessionAction::Report => {
                let body: ReportRequest = req.json().await?;
                arb.report_replica(&body.node, body.seq);
                self.save(&arb, at).await?;
                json!({"ok": true, "epoch": arb.epoch()})
            }
            SessionAction::Handover => {
                // 手动触发也用服务端时钟（生产里由 alarm 驱动）
                match arb.handover(at) {
                    Ok(h) => {
                        self.record_handover(h.new_epoch, &h.from, &h.to, at)?;
                        self.save(&arb, at).await?;
                        json!({
                            "ok": true, "from": h.from, "to": h.to,
                            "old_epoch": h.old_epoch, "new_epoch": h.new_epoch,
                        })
                    }
                    Err(e) => json!({"ok": false, "error": e.to_string()}),
                }
            }
            SessionAction::Status => {
                let reply = StatusReply {
                    session_id: arb.state().session_id.clone(),
                    holder: arb.holder().to_owned(),
                    epoch: arb.epoch(),
                    replica_seq: arb.state().replica_seq.clone(),
                    active: arb.active(),
                };
                serde_json::to_value(reply).unwrap_or(json!({"ok": false}))
            }
        };
        Response::from_json(&out)
    }

    /// 租约过期未续约：epoch 加 1、换持有人、记录交接事件。
    async fn alarm(&self) -> Result<Response> {
        let at = now_ms();
        // alarm 没有请求路径，从持久化状态取 session_id
        let mut arb = self.load("", at).await?;
        let out = match arb.handover(at) {
            Ok(h) => {
                self.record_handover(h.new_epoch, &h.from, &h.to, at)?;
                self.save(&arb, at).await?;
                json!({
                    "failover": true, "from": h.from, "to": h.to,
                    "old_epoch": h.old_epoch, "new_epoch": h.new_epoch,
                    "from_seq": h.from_seq,
                })
            }
            Err(e) => {
                // 没有可接管的热备时不再重设 alarm：否则空闲会话每 25 秒唤醒一次 DO，
                // 白白消耗免费额度。下一次续约或副本上报会重新排上 alarm。
                self.state.storage().put("lease", arb.state()).await?;
                json!({"failover": false, "error": e.to_string()})
            }
        };
        Response::from_json(&out)
    }
}


/// 池级 DO：名册、配对、SETUP_TOKEN 引导、吊销、nonce 去重。
/// 业务逻辑在 `jita_arbiter::coordinator_pool::CoordinatorPool`（纯 Rust、
/// native 可测）；这里只做 DO 持久化与 HTTP 分派。
#[durable_object]
pub struct PoolDo {
    state: State,
    env: Env,
}

impl PoolDo {
    async fn load(&self) -> Result<CoordinatorPool> {
        let stored: Option<CoordinatorPool> = self.state.storage().get("pool").await?;
        Ok(stored.unwrap_or_default())
    }

    async fn save(&self, pool: &CoordinatorPool) -> Result<()> {
        self.state.storage().put("pool", pool).await?;
        Ok(())
    }

    /// SETUP_TOKEN 是 Worker secret，不落盘。
    fn setup_token(&self) -> String {
        self.env
            .secret(SETUP_TOKEN_SECRET)
            .map(|s| s.to_string())
            .unwrap_or_default()
    }
}

fn reply<T: serde::Serialize>(value: T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(json!({ "ok": false }))
}

impl DurableObject for PoolDo {
    fn new(state: State, env: Env) -> Self {
        Self { state, env }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let path = req.path();
        let Some(CoordinatorPath::Pool { action }) = parse_path(&path) else {
            return Response::error("PoolDO 只接受 /pool/{action}", 404);
        };
        let at = now_ms();
        let mut pool = self.load().await?;
        let out = match action {
            PoolAction::Health => reply(HealthReply::new(at)),
            PoolAction::Init => {
                let body: PoolInitRequest = req.json().await?;
                reply(match pool.init(&self.setup_token(), &body, at) {
                    Ok(r) => r,
                    Err(e) => PoolInitReply {
                        ok: false,
                        pool_id: String::new(),
                        error: Some(e.to_string()),
                    },
                })
            }
            PoolAction::Join => {
                let body: JoinRequest = req.json().await?;
                reply(match pool.join(&body.node, &body.public_key) {
                    Ok(code) => JoinReply {
                        ok: true,
                        code,
                        error: None,
                    },
                    Err(e) => JoinReply {
                        ok: false,
                        code: String::new(),
                        error: Some(e.to_string()),
                    },
                })
            }
            PoolAction::Approve => {
                let body: ApproveRequest = req.json().await?;
                reply(match pool.approve(&body.code) {
                    Ok(()) => json!({"ok": true}),
                    Err(e) => json!({"ok": false, "error": e.to_string()}),
                })
            }
            PoolAction::Revoke => {
                let body: RevokeRequest = req.json().await?;
                reply(match pool.revoke(&body.node) {
                    Ok(()) => json!({"ok": true}),
                    Err(e) => json!({"ok": false, "error": e.to_string()}),
                })
            }
            PoolAction::Nodes => reply(pool.nodes()),
            PoolAction::VerifyAuth => {
                // /pool/verify-auth/{node}/{nonce}/{ts}
                let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
                let parsed = if parts.len() == 5 {
                    parts[4].parse::<u64>().ok().map(|ts| (parts[2], parts[3], ts))
                } else {
                    None
                };
                match parsed {
                    Some((node, nonce, ts)) => reply(match pool.verify_auth(node, nonce, ts, at) {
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
                    }),
                    None => reply(VerifyAuthReply {
                        ok: false,
                        public_key: String::new(),
                        error: Some("verify-auth 路径缺少 node/nonce/ts".into()),
                    }),
                }
            }
        };
        // verify_auth 会写 nonce，所有动作统一存回
        self.save(&pool).await?;
        Response::from_json(&out)
    }
}
