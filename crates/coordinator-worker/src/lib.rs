//! coordinator 的 Cloudflare Worker 入口（文档 01/02）。
//!
//! - `#[event(fetch)]` 按 session id 把请求路由到对应的 SessionDO；
//! - SessionDO 只存「谁能写」：租约、epoch、各节点副本 seq，不存会话内容；
//! - 状态持久化用 DO 的 SQLite（`new_sqlite_classes`）记录交接事件，
//!   用 storage KV 存 `LeaseState`；DO 内部单线程执行，仲裁天然串行；
//! - `alarm()` 在租约过期后触发唯一的原子步骤 epoch+1 换持有人；
//! - 仲裁逻辑直接复用 `harness-coordinator::LeaseArbiter`（同一套语义，
//!   也已在本地故障注入里验证过）。

use harness_coordinator::{DO_RESTART_GRACE_MS, LEASE_TTL_MS, LeaseArbiter, LeaseState};
use harness_protocol::{Epoch, Seq};
use serde::Deserialize;
use serde_json::json;
use worker::*;

const SESSION_DO: &str = "SESSION_DO";

fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}

#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let session_id = req.path().trim_start_matches('/').to_owned();
    if session_id.is_empty() {
        return Response::error("路径里缺少 session id", 400);
    }
    let namespace = env.durable_object(SESSION_DO)?;
    let stub = namespace.id_from_name(&session_id)?.get_stub()?;
    stub.fetch_with_request(req).await
}

#[derive(Deserialize)]
struct RenewBody {
    node: String,
    epoch: Epoch,
    now_ms: u64,
}
#[derive(Deserialize)]
struct ReportBody {
    node: String,
    seq: Seq,
}
#[derive(Deserialize)]
struct HandoverBody {
    now_ms: u64,
}

/// 每个会话一个 SessionDO：租约与 epoch、各节点副本 seq、中继。
#[durable_object]
pub struct SessionDo {
    state: State,
    #[allow(dead_code)]
    env: Env,
}

impl SessionDo {
    /// DO 内存不缓存状态：每次请求都从持久化读回来重建仲裁器。
    async fn load(&self) -> Result<LeaseArbiter> {
        let stored: Option<LeaseState> = self.state.storage().get("lease").await?;
        Ok(match stored {
            Some(s) => LeaseArbiter::from_state(s),
            None => LeaseArbiter::new("unknown", "bootstrap", 0, now_ms()),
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
        let mut arb = self.load().await?;
        let at = now_ms();
        let out = match req.path().as_str() {
            "/renew" => {
                let body: RenewBody = req.json().await?;
                let now = body.now_ms;
                let r = match arb.renew(&body.node, body.epoch, now) {
                    Ok(()) => json!({"ok": true, "epoch": arb.epoch()}),
                    Err(e) => json!({"ok": false, "error": e.to_string()}),
                };
                self.save(&arb, now).await?;
                r
            }
            "/report" => {
                let body: ReportBody = req.json().await?;
                arb.report_replica(&body.node, body.seq);
                self.save(&arb, at).await?;
                json!({"ok": true, "epoch": arb.epoch()})
            }
            "/handover" => {
                let body: HandoverBody = req.json().await?;
                match arb.handover(body.now_ms) {
                    Ok(h) => {
                        self.record_handover(h.new_epoch, &h.from, &h.to, body.now_ms)?;
                        self.save(&arb, body.now_ms).await?;
                        json!({
                            "ok": true, "from": h.from, "to": h.to,
                            "old_epoch": h.old_epoch, "new_epoch": h.new_epoch,
                        })
                    }
                    Err(e) => json!({"ok": false, "error": e.to_string()}),
                }
            }
            _ => json!({
                "session_id": arb.state().session_id,
                "holder": arb.holder(),
                "epoch": arb.epoch(),
                "replica_seq": arb.state().replica_seq,
            }),
        };
        Response::from_json(&out)
    }

    /// 租约过期未续约：epoch 加 1、换持有人、记录交接事件。
    async fn alarm(&self) -> Result<Response> {
        let mut arb = self.load().await?;
        let at = now_ms();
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
