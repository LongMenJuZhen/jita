//! Cloudflare Worker + Durable Object：多机仲裁者（最小版）。
//!
//! 每个会话一个 `SessionDO`，只存「谁能写」：
//! - holder、epoch、各节点已复制的 replica seq
//! - HTTP 入口只做路由；请求经 `SESSION_DO` 绑定转发到对应会话的 DO
//! - 每次续约/上报后设置 alarm；alarm 触发时租约已过期且存在热备，就 epoch+1 并换持有人
//!
//! 注意：这是最小实验版，还没有做节点身份签名鉴权。设置 Worker secret
//! `AUTH_TOKEN` 后，所有 `/s/...` 请求必须带 `x-jita-token`；不设置则允许本地调试。
//! 正式版应改成名册公钥 + ed25519 签名（见 docs/13-cloudflare.md）。

use crate::lease::{BOOTSTRAP_HOLDER, DO_RESTART_GRACE_MS, LEASE_TTL_MS, LeaseArbiter, LeaseState};
use crate::presence::{NODE_HEARTBEAT_MS, NODE_OFFLINE_AFTER_MS, PoolPresence};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use worker::*;

const SESSION_DO: &str = "SESSION_DO";
const POOL_DO: &str = "POOL_DO";
const POOL_ID: &str = "pool";
const LEASE_KEY: &str = "lease";
const POOL_KEY: &str = "pool";
const AUTH_HEADER: &str = "x-jita-token";
const AUTH_SECRET: &str = "AUTH_TOKEN";

fn now_ms() -> u64 {
    worker::js_sys::Date::now() as u64
}

/// `/s/{session_id}/{action}`
fn parse_session_path(path: &str) -> Option<(String, String)> {
    let mut parts = path.trim_matches('/').split('/');
    let root = parts.next()?;
    let session_id = parts.next()?;
    let action = parts.next()?;
    if parts.next().is_some() || root != "s" || session_id.is_empty() || action.is_empty() {
        return None;
    }
    Some((session_id.to_owned(), action.to_owned()))
}

/// `/pool/{action}`
fn parse_pool_action(path: &str) -> Option<String> {
    let mut parts = path.trim_matches('/').split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("pool"), Some(action), None) if !action.is_empty() => Some(action.to_owned()),
        _ => None,
    }
}

fn auth_token(env: &Env) -> Option<String> {
    env.secret(AUTH_SECRET)
        .ok()
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
}

#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let path = req.path();
    if path == "/health" {
        return Response::from_json(&json!({
            "ok": true,
            "service": "jita-coordinator",
            "now_ms": now_ms(),
        }));
    }

    if let Some(token) = auth_token(&env) {
        let got = req.headers().get(AUTH_HEADER)?;
        if got.as_deref() != Some(token.as_str()) {
            return Response::error("未授权：缺少或错误的 x-jita-token", 401);
        }
    }

    if parse_pool_action(&path).is_some() {
        let namespace = env.durable_object(POOL_DO)?;
        let stub = namespace.id_from_name(POOL_ID)?.get_stub()?;
        return stub.fetch_with_request(req).await;
    }

    let Some((session_id, _action)) = parse_session_path(&path) else {
        return Response::error(
            "未知路径：/health、/pool/{action} 或 /s/{session_id}/{action}",
            404,
        );
    };

    let namespace = env.durable_object(SESSION_DO)?;
    let stub = namespace.id_from_name(&session_id)?.get_stub()?;
    stub.fetch_with_request(req).await
}

#[derive(Deserialize)]
struct NodeEpochBody {
    node: String,
    epoch: u64,
}

#[derive(Deserialize)]
struct ReportBody {
    node: String,
    seq: u64,
}

#[derive(Deserialize)]
struct HeartbeatBody {
    node: String,
}

#[durable_object]
pub struct SessionDo {
    state: State,
    #[allow(dead_code)]
    env: Env,
}

impl SessionDo {
    async fn load(&self, session_id: &str, now: u64) -> Result<LeaseArbiter> {
        let stored: Option<LeaseState> = self.state.storage().get(LEASE_KEY).await?;
        Ok(match stored {
            Some(state) => LeaseArbiter::from_state(state),
            None => LeaseArbiter::new(session_id, BOOTSTRAP_HOLDER, 0, now),
        })
    }

    /// 只写状态，不动 alarm（alarm 自己处理失败时用，避免空转）。
    async fn persist(&self, arb: &LeaseArbiter) -> Result<()> {
        self.state.storage().put(LEASE_KEY, arb.state()).await?;
        Ok(())
    }

    /// 写状态并安排下一次过期唤醒；空闲会话取消 alarm。
    async fn persist_and_schedule(&self, arb: &LeaseArbiter) -> Result<()> {
        self.persist(arb).await?;
        if arb.active() {
            self.schedule_from(arb).await?;
        } else {
            self.state.storage().delete_alarm().await?;
        }
        Ok(())
    }

    async fn schedule_from(&self, arb: &LeaseArbiter) -> Result<()> {
        let now = now_ms();
        let deadline = arb
            .state()
            .last_renewal_ms
            .saturating_add(LEASE_TTL_MS)
            .saturating_add(DO_RESTART_GRACE_MS);
        // workers-rs 的 Duration 是相对当前的偏移，不是绝对时间戳。
        let offset_ms = deadline.saturating_sub(now);
        self.state
            .storage()
            .set_alarm(Duration::from_millis(offset_ms))
            .await?;
        Ok(())
    }
}

fn err_reply(arb: &LeaseArbiter, error: impl ToString) -> Result<Response> {
    Response::from_json(&json!({
        "ok": false,
        "epoch": arb.epoch(),
        "error": error.to_string(),
    }))
}

impl DurableObject for SessionDo {
    fn new(state: State, env: Env) -> Self {
        Self { state, env }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let path = req.path();
        let Some((session_id, action)) = parse_session_path(&path) else {
            return Response::error("DO 只接受 /s/{session_id}/{action}", 404);
        };

        let now = now_ms();
        let mut arb = self.load(&session_id, now).await?;

        match action.as_str() {
            // 首次 claim / 空闲接手 / 活跃续约都走这里，按当前状态自动判定。
            "renew" | "claim" => {
                let body: NodeEpochBody = match req.json().await {
                    Ok(body) => body,
                    Err(e) => return Response::error(format!("请求体解析失败：{e}"), 400),
                };
                let before_holder = arb.holder().to_owned();
                let before_epoch = arb.epoch();
                match arb.claim(&body.node, body.epoch, now) {
                    Ok(switched) => {
                        self.persist_and_schedule(&arb).await?;
                        let handover = if switched && before_holder != BOOTSTRAP_HOLDER {
                            Some(json!({
                                "from": before_holder,
                                "to": arb.holder(),
                                "old_epoch": before_epoch,
                                "new_epoch": arb.epoch(),
                            }))
                        } else {
                            None
                        };
                        Response::from_json(&json!({
                            "ok": true,
                            "epoch": arb.epoch(),
                            "holder": arb.holder(),
                            "active": arb.active(),
                            "handover": handover,
                        }))
                    }
                    Err(e) => err_reply(&arb, e),
                }
            }

            // driver 回合正常结束：标记空闲并取消 alarm。
            "release" => {
                let body: NodeEpochBody = match req.json().await {
                    Ok(body) => body,
                    Err(e) => return Response::error(format!("请求体解析失败：{e}"), 400),
                };
                match arb.release(&body.node, body.epoch) {
                    Ok(()) => {
                        self.persist_and_schedule(&arb).await?;
                        Response::from_json(&json!({
                            "ok": true,
                            "epoch": arb.epoch(),
                            "holder": arb.holder(),
                            "active": arb.active(),
                        }))
                    }
                    Err(e) => err_reply(&arb, e),
                }
            }

            // 热备上报自己已收到的最新 seq；下次替补优先选副本最新者。
            "report" => {
                let body: ReportBody = match req.json().await {
                    Ok(body) => body,
                    Err(e) => return Response::error(format!("请求体解析失败：{e}"), 400),
                };
                arb.report_replica(&body.node, body.seq);
                self.persist_and_schedule(&arb).await?;
                Response::from_json(&json!({
                    "ok": true,
                    "epoch": arb.epoch(),
                    "holder": arb.holder(),
                    "node": body.node,
                    "seq": body.seq,
                }))
            }

            // 手动触发一次交接（生产由 alarm 驱动；调试用）。
            "handover" => match arb.handover(now) {
                Ok(h) => {
                    self.persist_and_schedule(&arb).await?;
                    Response::from_json(&json!({
                        "ok": true,
                        "from": h.from,
                        "to": h.to,
                        "old_epoch": h.old_epoch,
                        "new_epoch": h.new_epoch,
                        "from_seq": h.from_seq,
                    }))
                }
                Err(e) => err_reply(&arb, e),
            },

            "status" => Response::from_json(&json!({
                "ok": true,
                "session_id": session_id,
                "now_ms": now,
                "expired": arb.expired(now),
                "active": arb.active(),
                "holder": arb.holder(),
                "epoch": arb.epoch(),
                "replica_seq": arb.state().replica_seq,
            })),

            other => Response::error(format!("未知动作：{other}"), 404),
        }
    }

    /// 租约过期：如果仍有活跃会话且有热备，epoch+1 并换持有人。
    async fn alarm(&self) -> Result<Response> {
        let now = now_ms();
        let stored: Option<LeaseState> = self.state.storage().get(LEASE_KEY).await?;
        let Some(state) = stored else {
            return Response::from_json(&json!({
                "failover": false,
                "error": "没有租约状态",
            }));
        };
        let mut arb = LeaseArbiter::from_state(state);
        match arb.handover(now) {
            Ok(h) => {
                self.persist_and_schedule(&arb).await?;
                Response::from_json(&json!({
                    "failover": true,
                    "from": h.from,
                    "to": h.to,
                    "old_epoch": h.old_epoch,
                    "new_epoch": h.new_epoch,
                    "from_seq": h.from_seq,
                }))
            }
            Err(e) => {
                // 没有热备 / 会话空闲：只存状态，不再排 alarm，等下一次续约或上报重新排。
                // alarm 比截止时间早到时，按剩余时间重新排。
                self.persist(&arb).await?;
                if arb.active() && !arb.expired(now) {
                    self.schedule_from(&arb).await?;
                }
                Response::from_json(&json!({
                    "failover": false,
                    "error": e.to_string(),
                }))
            }
        }
    }
}

/// 池级 DO：一个池只有一个实例，维护节点名册与在线状态。
#[durable_object]
pub struct PoolDo {
    state: State,
    #[allow(dead_code)]
    env: Env,
}

impl PoolDo {
    async fn load(&self) -> Result<PoolPresence> {
        let stored: Option<PoolPresence> = self.state.storage().get(POOL_KEY).await?;
        Ok(stored.unwrap_or_default())
    }

    async fn persist(&self, presence: &PoolPresence) -> Result<()> {
        self.state.storage().put(POOL_KEY, presence).await?;
        Ok(())
    }
}

impl DurableObject for PoolDo {
    fn new(state: State, env: Env) -> Self {
        Self { state, env }
    }

    async fn fetch(&self, mut req: Request) -> Result<Response> {
        let path = req.path();
        let Some(action) = parse_pool_action(&path) else {
            return Response::error("PoolDO 只接受 /pool/{action}", 404);
        };

        let now = now_ms();
        let mut presence = self.load().await?;

        match action.as_str() {
            // 节点定期上报心跳；未知节点会被登记进来。
            "heartbeat" => {
                let body: HeartbeatBody = match req.json().await {
                    Ok(body) => body,
                    Err(e) => return Response::error(format!("请求体解析失败：{e}"), 400),
                };
                match presence.heartbeat(&body.node, now) {
                    Ok(view) => {
                        self.persist(&presence).await?;
                        Response::from_json(&json!({
                            "ok": true,
                            "now_ms": now,
                            "node": view.name,
                            "last_seen_ms": view.last_seen_ms,
                            "online": view.online,
                        }))
                    }
                    Err(e) => Response::from_json(&json!({
                        "ok": false,
                        "now_ms": now,
                        "error": e.to_string(),
                    })),
                }
            }

            // 查看节点名单与在线状态（按名字排序）。
            "nodes" | "status" => Response::from_json(&json!({
                "ok": true,
                "now_ms": now,
                "heartbeat_ms": NODE_HEARTBEAT_MS,
                "offline_after_ms": NODE_OFFLINE_AFTER_MS,
                "nodes": presence.nodes(now),
                "online": presence.online_nodes(now),
            })),

            other => Response::error(format!("未知 pool 动作：{other}"), 404),
        }
    }
}
