# jita-worker

最小多机 coordinator：Cloudflare Worker + 两类 Durable Object。

## 结构

- `src/lease.rs`：纯租约状态机（`LeaseArbiter` / `LeaseState`），native 和 wasm32 共用，可直接 `cargo test`
- `src/presence.rs`：纯节点在线状态（心跳 / 离线判定），同样 native 可测
- `src/cloud.rs`：仅 wasm32 编入，Worker 入口、`SessionDO`、`PoolDO`

## 接口

### 会话租约：`SessionDO`（每个会话一个）

| 请求 | 作用 |
| --- | --- |
| `POST /s/{session_id}/claim` | 首个 driver 接手 / 空闲会话接手（活跃时等同续约） |
| `POST /s/{session_id}/renew` | 同上，日常续约也发这个 |
| `POST /s/{session_id}/release` | driver 正常结束回合，标记空闲 |
| `POST /s/{session_id}/report` | 热备上报已收到的副本 seq：`{"node":"b","seq":12}` |
| `POST /s/{session_id}/handover` | 手动触发交接（调试用；线上由 alarm 触发） |
| `GET /s/{session_id}/status` | 查看租约状态 |

### 节点在线状态：`PoolDO`（整个池一个）

| 请求 | 作用 |
| --- | --- |
| `POST /pool/heartbeat` | 节点心跳：`{"node":"a"}` |
| `GET /pool/nodes` | 列出全部节点、`last_seen_ms`、是否在线 |
| `GET /pool/status` | 同上（别名） |

节点每 5 秒发一次心跳；超过 15 秒没有心跳视为离线。在线状态是读的时候按当前时间算的，不需要定时任务去改。

`/health` 为健康检查。设置 Worker secret `AUTH_TOKEN` 后，`/s/...` 和 `/pool/...` 需带 `x-jita-token` 请求头。

## 测试

```powershell
cargo test                                    # native，跑租约和在线状态单测
cargo check -p jita-worker --target wasm32-unknown-unknown
```

## 本地运行

```powershell
rustup target add wasm32-unknown-unknown
cargo install worker-build
cd crates/worker
npx wrangler dev
```

租约 TTL 是 20 秒，另有 5 秒宽限。本地测替补：`a` 先 `renew`，`b` 上报 `report`，然后等约 25 秒让 alarm 触发（或直接调 `handover`）：

```powershell
curl -X POST http://127.0.0.1:8787/s/s1/renew   -d '{"node":"a","epoch":0}'
curl -X POST http://127.0.0.1:8787/s/s1/report  -d '{"node":"b","seq":10}'
curl http://127.0.0.1:8787/s/s1/status

curl -X POST http://127.0.0.1:8787/pool/heartbeat -d '{"node":"a"}'
curl http://127.0.0.1:8787/pool/nodes
```

## 设计边界

- 云上只存租约、epoch、replica seq、节点心跳，不存会话日志、工作区、浏览器状态、凭据。
- 还没有做节点签名鉴权；正式版用名册公钥 + ed25519 签名。
- `PoolDO` 目前只做在线状态；名册、配对、吊销、能力上报后续再加。
