//! coordinator 的 Cloudflare Worker 入口（文档 01/02、13）。
//!
//! - `#[event(fetch)]` 用 `jita_protocol::coordinator::parse_path` 把
//!   **session id 与动作分开**，按 id 路由到对应 SessionDO，原路径转发给 DO；
//! - SessionDO 只存「谁能写」：租约、epoch、各节点副本 seq，不存会话内容；
//! - 租约时间一律用 coordinator 服务端时钟（DO 里 `Date::now()`），
//!   请求体不接受调用方的 `now_ms`（`RenewRequest` 带 deny_unknown_fields）；
//! - alarm() 在租约过期后触发唯一的原子步骤 epoch+1 换持有人；
//! - 仲裁逻辑直接复用 `jita_arbiter::LeaseArbiter`（同一套语义，本地故障注入已验证）。

use jita_arbiter::{DO_RESTART_GRACE_MS, LEASE_TTL_MS, LeaseArbiter, LeaseState};
use jita_protocol::coordinator::{
    CoordinatorPath, HealthReply, RenewReply, RenewRequest, ReportRequest, SessionAction,
    StatusReply, parse_path,
};
use jita_protocol::Epoch;
use serde_json::json;
use worker::*;

const SESSION_DO: &str = "SESSION_DO";

fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}

#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let path = req.path();
    match parse_path(&path) {
        Some(CoordinatorPath::Health) => Response::from_json(&HealthReply::new(now_ms())),
        Some(CoordinatorPath::Session { id, .. }) => {
            let namespace = env.durable_object(SESSION_DO)?;
            let stub = namespace.id_from_name(&id)?.get_stub()?;
            // 转发原请求：DO 里再次 parse_path 得到动作，不会把动作吞进 id
            stub.fetch_with_request(req).await
        }
        // PoolDO 在阶段 2 接入；先明确回 501，不静默落到状态查询
        Some(CoordinatorPath::Pool { .. }) => {
            Response::error("PoolDO 尚未实现（文档 13 阶段 2）", 501)
        }
        None => Response::error("未知路径：应为 /health、/s/{id}[/{action}]", 404),
    }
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
        // 每次续约/交接后重设 alarm（TTL + DO 重启宽限）
        self.state
            .storage()
            .set_alarm((at_ms + LEASE_TTL_MS + DO_RESTART_GRACE_MS) as i64)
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
                let reply = match arb.renew(&body.node, body.epoch, at) {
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
                self.save(&arb, at).await?;
                serde_json::to_value(reply).unwrap_or(json!({"ok": false}))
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
                self.save(&arb, at).await?;
                json!({"failover": false, "error": e.to_string()})
            }
        };
        Response::from_json(&out)
    }
}

