# 13 · Cloudflare 接入与可视化配置

> 状态：**已实现**（阶段 1–8，用户 2026-11-20 确认）。本文是设计建议，实现中的修订见第 11 节；验收记录见 [desktop-story-report.md](desktop-story-report.md)。
> 目标：用户不碰命令行和 `wrangler.toml`，在界面里完成"部署 coordinator → 接入节点 → 看状态 → 出问题时知道怎么办"；
> 单机用户全程看不到、也不需要这些。
> 本文只管**怎么接**。仲裁语义（租约、epoch、替补）不变，见 [02](02-session-and-failover.md)。

## 1. 现状盘点（实现与文档的差距）

读了 `crates/worker`、`crates/arbiter`、`crates/jita` 之后确认：

| 项 | 文档说的 | 代码里的实际情况 |
| --- | --- | --- |
| 节点连 coordinator | 续约、上报副本 seq、`jita join https://<coordinator>` | **节点侧没有任何 coordinator 客户端**。多机仲裁只有服务端半边 |
| PoolDO（名册、配对、证书公钥） | 文档 01 列了两类 DO | **只有 SessionDO**，PoolDO 未实现 |
| 鉴权 | 文档 04：节点与 coordinator 之间全走 mTLS | **没有任何鉴权**，知道 URL 的人都能续约、触发交接 |
| 路由 | — | 入口把整个路径当 session id（`/{session_id}`），再把**同一个请求**转给 DO；DO 里却按 `/renew`、`/report`、`/handover` 匹配路径。经 Worker 入口时动作永远到不了 DO，只会落到"查询状态"分支（阶段 1 写 native 测试证明后修） |
| DO 初始化 | — | `LeaseArbiter::new("unknown", "bootstrap", …)` 把 session_id 写死成 `unknown`，日志里的交接事件与实际会话对不上；应从路径取真实 id |
| 时钟 | 文档 02：租约 TTL 20 秒 | 续约、交接请求体里的 `now_ms` 来自调用方（节点）的时钟；设备时钟不准会误判过期或延长租约 |
| 部署 | — | 手动：装 wrangler、`cargo install worker-build`、`wrangler deploy` |
| 界面 | 文档 09：池概览页有 coordinator 状态（延迟）；"连不上 coordinator"芯片 | 没有 |

结论：这不是"加一个设置页"，而是把多机这条线从服务端半边补成完整链路。

## 2. 设计总览

```mermaid
flowchart LR
    gui["「多机」页 / jita cloud …"]
    cfg["coordinator.toml<br/>0600，只在本机"]
    node["节点：DriverLease 后台任务"]
    cf["coordinator（Worker + SessionDO + PoolDO）"]
    gui -->|部署 / 接入| cf
    gui -->|写入| cfg
    cfg --> node
    node -->|签名请求：续约 · 上报 seq| cf
```

四个部件，各自单一职责：

1. **契约**（`jita-protocol`）：节点与 coordinator 之间的请求/响应类型，worker、节点客户端、本地模拟器三方共用。
2. **coordinator**（`jita-worker`）：补鉴权、修路由、服务端时钟、PoolDO、`/health`。
3. **节点侧**（`jita-core`）：`coordinator.toml` + `DriverLease`（后台续约，热路径不走网络）+ 失败时的降级。
4. **部署与界面**（`jita`）：`jita cloud …` 命令与「多机」页，共用同一份部署代码。

## 3. 配置模型

文件 `~/.config/jita/coordinator.toml`（权限 0600，与 `provider.toml` 同目录同机制，逻辑放 `jita-core::config`）：

```toml
# 留空或文件不存在 = 单机，使用本地仲裁
url = "https://jita-coordinator.<账号子域>.workers.dev"
pool_id = "..."          # 池 id，由部署时生成
node_name = "pc"         # 本机在池里的名字
```

- 节点私钥**不进这个文件**：沿用节点已有的 ed25519 身份（iroh 的那把），与会话密钥一样只存在本机。
- 环境变量 `JITA_COORDINATOR_URL` 优先于文件，行为同 `JITA_PROVIDER_*`。
- Cloudflare 的 **API Token 绝不落盘、绝不进日志**：只在「部署」那一次操作里放在内存中，用完清零（见第 5 节）。

## 4. 鉴权

文档 04 写的是 mTLS。workers.dev 域名上不好做客户端证书校验（需要自定义域名和额外产品，且不一定免费），所以改成**应用层签名**：

- 每个节点有一把 ed25519 身份密钥，公钥登记在 PoolDO 的名册里。
- 每个请求带 `node`、`ts`、`nonce` 和签名（对 方法 + 路径 + 请求体哈希 + ts + nonce 签名）。coordinator 用名册里的公钥校验，`ts` 与服务端时钟差超过 60 秒拒收，`nonce` 在窗口内去重防重放。
- **首个节点的引导**：部署时生成一个一次性的 `SETUP_TOKEN`，作为 Worker secret 写入；第一个节点用它登记自己的公钥并创建池，随后该 token 作废。
- **后续节点入池**沿用文档 04 的配对流程（配对码、客户端批准），`jita join` 把节点公钥提交给 PoolDO；批准后才进入名册。吊销 = 从名册删除，该节点此后所有请求被拒。
- 不用"所有节点共享一个令牌"：一台设备丢了就得全池换令牌，也无法区分谁在调用。
- 文档 04 里"节点证书 90 天"的措辞需同步：改为"名册里的节点公钥 + 可选过期时间"，是否要过期另议。

## 5. 部署（界面里一键，不依赖 wrangler）

**不让用户装 node、wrangler、worker-build。** 做法：

- 发布版的 `jita` 把**预编译好的 worker 包**（WASM + shim，由发布流程用 `worker-build` 产出）嵌进二进制。
- 用 Cloudflare 的 REST API 直接上传：创建/更新 Worker 脚本（带 Durable Object 绑定与迁移）、写入 secret、启用 workers.dev 子域。具体端点和参数 hy4 实现前先对照 Cloudflare 当前官方文档核实，不凭记忆写。
- 开发构建没有嵌入的包时，「部署」按钮置灰并说明原因，同时提供 `jita cloud deploy --bundle <目录>` 指向本地构建产物。

用户流程：

1. 打开「多机」页 → 点「部署到我的 Cloudflare」。
2. 页面说明所需权限，并给出创建 API Token 的入口与**最小权限模板**（只要 `Account · Workers Scripts · Edit` 一条；Account ID 留空时再加 `Account Settings · Read`，详见第 10 节）；用户把 Token 粘贴进输入框。
3. Jita 列出账号（多个账号时让用户选），检查是否已启用 workers.dev 子域（没有就提示去 Cloudflare 控制台启用一次，附链接）。
4. 部署：显示步骤进度（上传脚本 → 设置 secret → 登记第一个节点），失败显示 Cloudflare 返回的原文与建议。
5. 成功后自动填好 `url`、`pool_id` 并保存 `coordinator.toml`，Token 立即从内存清除。页面明确说"Token 没有被保存，之后不需要它"。
6. 升级 worker（版本更新）、销毁 coordinator 都要再次输入 Token，同一入口。

已有 coordinator 的用户（换新机器入池）走另一条路：「加入已有的池」只填 URL，生成配对码，等老节点在客户端批准。

## 6. 节点侧行为

**DriverLease**：每个由本节点驱动的会话一个后台任务，负责续约，对外只暴露一个本地可读的状态 `{epoch, valid_until}`：

- `valid_until` 用节点的**单调时钟**、按"收到最近一次成功续约响应的时刻 + TTL"计算（只看自己观察到的时间，不信任何一方的绝对时间戳）。
- 会话日志写入、外部副作用闸门只读这个本地状态，**热路径不做网络请求**。
- 续约请求不再带 `now_ms`：租约时间一律用 coordinator 自己的时钟（DO 里取）。
- 请求失败按退避重试；超过 `DRIVER_ISOLATION_MS`（现有常量 15 秒）仍未成功，状态变为"失去租约"：外部副作用暂停，内部工作照常（与文档 02 一致）。

**降级规则**（写成测试）：

| 情况 | 行为 |
| --- | --- |
| 未配置 coordinator | 本地仲裁，同现在 |
| 已配置，池里只有本节点 | 继续运行；coordinator 不可达只在界面提示，不暂停外部副作用（没有可替补的人） |
| 已配置，池里有其他节点，coordinator 不可达 | driver 内部工作继续、外部副作用暂停；热备无法被授予租约，所以不会误接管 |
| 令牌/签名被拒（401/403） | 界面提示"本节点已被移出池或密钥不匹配"，不重试轰炸 |
| coordinator 返回 epoch 比本地大 | 本节点已被替补，停止写入，走文档 02 的分叉处理 |

## 7. 从单机升级到多机、以及退回

- **升级**：「部署」成功后多一步"迁移"：把本地仲裁里的 epoch 和名册上传给 coordinator（`POST /pool/init`，一次性，需要 SETUP_TOKEN）。正在运行的会话：先让 driver 完成当前工具调用并暂停写入，迁完后以迁移后的 epoch 继续。（文档 08 的未决项"先暂停再迁，还是在线迁"，这里选**先暂停再迁**，因为简单且可测。）
- **退回单机**：「断开 coordinator」把 coordinator 当前的 epoch 导回本地仲裁（取较大值），删除 `coordinator.toml`；不删除 Cloudflare 上的 Worker，另给一个"销毁 coordinator"按钮（需 Token，二次确认）。

## 8. 界面

**「多机」页**（与「凭据」页并列，`Ctrl+Shift+M`，也是池概览页头部 coordinator 状态的详情）：

| 状态 | 页面内容 |
| --- | --- |
| 未配置（单机） | 一句话说明"单机已完整可用，多机才需要 Cloudflare"；两个按钮：「部署到我的 Cloudflare」「加入已有的池」 |
| 部署中 | 步骤进度条与日志，可取消 |
| 已连接 | 地址、延迟、池名、节点名；仲裁者：Cloudflare；各节点最近心跳；按钮：「测试连接」「升级 worker」「断开（退回单机）」 |
| 异常 | 琥珀色横幅写明原因（不可达 / 被拒 / 时钟偏差过大）与对应操作，不用红色模态框 |

- 顶栏芯片（文档 09 已定义）：`coordinator 不可达 · 不能替补，外部操作暂停` 直接来自 `DriverLease` 的状态。
- 池概览页头的"coordinator 状态（延迟）"用同一份状态。
- 所有按钮和输入框键盘可达；Token 输入框默认遮蔽，有"显示"开关，粘贴后不回显到任何日志。

### 实现（hy4，2026-11-21）

「多机」配置已按本节落地，全部在 GUI 内完成（不需要先会命令行）。**位置：设置页（主区域页面，
不是弹窗）里的「多机 · Cloudflare」分区**；`Ctrl+Shift+M` 进入，`Esc` 或页头「← 返回会话」退出。
设置页头另有「Cloudflare 控制台」「创建 API Token」直达按钮（不用先滚到分区）：

- **未配置（单机）**：说明 + 完整配置表单：
  - `Cloudflare API Token`（默认遮蔽，有「显示」开关，部署/销毁后自动清空、不保存）；
  - `Account ID`（可留空，由 `jita cloud deploy` 调 `/accounts` 自动探测）；
  - `Worker 名称`（默认 `jita-coordinator`；冒烟/多环境建议唯一名）；
  - `Worker 包目录`（开发版必需：含 `index.js` + `index_bg.wasm`，即 `worker-build --release` 在 `crates/worker/build` 的产物；发布版嵌入包后可留空）；
  - `API 地址`（默认官方，本地模拟时改）；
  - 权限最小清单 + 「打开 Token 创建页」入口；部署按钮；销毁（二次确认）；「加入已有的池」。
- **已连接**：地址 / 池 / 本机节点 / 仲裁者 / 名册；「测试连接」「断开（退回单机）」；「销毁 coordinator
  （删除 Worker）」需再次输入 Token 并二次确认（断开只删本地配置，销毁才删 Cloudflare 资源）。
- **错误展示**：子进程 stderr/stdout 原文直接显示（含 Cloudflare 返回的错误），不用笼统提示。
- **Token 卫生**：只通过环境变量传给子进程，不出现在命令行参数、不落盘、不进日志；用完即清。

**未实现（如实标注，不虚标）**：部署进度条与取消（子进程一次性返回）、延迟显示（`status_json` 暂无
latency 字段）、已连接页的「升级 worker」按钮；这些留到后续阶段。

## 9. 实现阶段（每阶段一个提交，`cargo test --workspace` 全绿）

1. **契约与服务端修复**：`jita-protocol` 增加 coordinator 请求/响应类型与**路由解析纯函数**（worker 是 WASM、native 跑不了 DO，所以解析逻辑放协议层，测试也在协议层跑）；worker 修路由（动作与 session id 分开，如 `/s/{id}/renew`）、改用服务端时钟、用真实 session id 初始化 DO、加 `/health`；先写测试证明路由问题确实存在，再修。
2. **鉴权与 PoolDO**：签名校验、重放防护、名册、SETUP_TOKEN 引导、配对与吊销接口。
3. **节点侧**：`coordinator.toml` 与环境变量；`DriverLease`；第 6 节降级表对应的测试；单机路径完全不变。
4. **本地模拟 coordinator**：`jita dev coordinator-sim`，用同一份 `jita-arbiter` 与契约实现 HTTP 服务（**不依赖 Cloudflare、node、wrangler**），供故障注入使用：断网、重启 coordinator、返回错误、时钟偏移。**新增** sim 端到端门槛；原 M3 的本地语义门槛（handover / failover_drill / netns_failover / side_effect）保留——全改成对 sim 跑会丢掉已有的正确性覆盖。
5. **部署**：Cloudflare API 客户端、嵌入的 worker 包、`jita cloud deploy|status|destroy`；用**本地模拟 HTTP 服务**端到端验证请求/响应（不用录制的单元测试）；无真实账号时命令明确说明原因并退出，可选真实账号冒烟仅在 `JITA_CF_TEST_TOKEN` 时运行，用唯一 Worker 名并在结束时清理。
6. **界面**：「多机」页、池概览页头、顶栏芯片；对应故事见 `docs/12` 的 S11c。
7. **迁移与退回**：第 7 节两条路径及测试（含迁移中途 kill）。
8. **文档同步**：`docs/01`、`02`、`04`（mTLS 改签名）、`05`、`07`、`08`（免费额度、迁移方案）、`09`、README。

## 10. 实现时核实 / 用户可选项

1. **免费额度（已做第一轮降频）**：原设计 driver 和热备都每 5 秒发一次，一个会话一天约 3.5 万次请求。现已改为：
   - 只有 driver 续约，间隔 8 秒（`HEARTBEAT_MS`），一个会话一天约 1.1 万次；
   - 热备不续约，只在副本 seq 变化时上报，间隔不短于 30 秒（`STANDBY_REPORT_MIN_MS`）；
   - 只给**正在运行**的会话续约，空闲会话没有任何请求。
   - TTL（20 秒）和宽限（5 秒）不变，所以"30 秒内接管"的门槛不受影响。
   若仍嫌多，下一步是节点级心跳（一次请求带上该节点所有会话）。具体额度与 DO 请求的计费方式以 Cloudflare 当前定价为准，阶段 1 前按官方定价核对一次。
2. **中继**：文档 05 说打洞失败时经 SessionDO 中继。iroh 自带中继服务器，可能无需自己在 DO 里做 WebSocket 中继；本文不涉及，建议单独评估后再决定（能省一大块工作）。
3. **workers.dev 子域**：账号第一次使用 Workers 时需要用户注册一个子域，部署流程里无法代办，只能引导。
4. **嵌入 worker 包的发布流程**：需要 CI 产出 WASM 并在构建 `jita` 时嵌入（`include_bytes!` 或构建脚本）；开发环境缺省时的行为见第 5 节。
5. **Token 权限（已对照官方文档核实，见下）**。

### 创建 API Token（逐步）

**只需要一条权限：`Account` · `Workers Scripts` · `Edit`。**

1. 控制台右上角头像 → **My Profile（我的个人资料）** → **API Tokens（API 令牌）** → **Create Token（创建令牌）** → 最下面「Create Custom Token / 自定义令牌」→ **Get started**。
2. **Token name** 随便起，如 `jita-deploy`。
3. **Permissions（权限）**：只有一行，三个下拉依次选 `Account` → `Workers Scripts` → `Edit`。
4. **Account Resources（账号资源）**：`Include` → `Specific account` → 选你的账号。
5. **TTL（有效期）**：建议设一两天，部署完就失效。
6. **Continue to summary** → **Create Token**。Token 只显示一次（前缀 `cfut_`），当场复制。

各接口需要的权限（官方 API 页面的 Accepted Permissions，接口页里写 `Workers Scripts Write`，控制台里这一级叫 `Edit`，是同一项）：

| 调用 | 需要的权限 |
| --- | --- |
| 上传脚本（含 Durable Object 绑定与迁移）`PUT …/workers/scripts/{name}` | Workers Scripts Write |
| 写 secret `PUT …/scripts/{name}/secrets` | Workers Scripts Write |
| 启用脚本的 workers.dev `POST …/scripts/{name}/subdomain` | Workers Scripts Write |
| 查询账号子域 `GET …/workers/subdomain` | Workers Scripts Write 或 Read 均可 |
| 注册账号子域 `PUT …/workers/subdomain` | Workers Scripts Write |
| 销毁脚本 `DELETE …/scripts/{name}` | Workers Scripts Write |
| 列账号 `GET /accounts`（仅 Account ID 留空时才调用） | 官方页面没写明，**未核实** |

- 所以**填了 Account ID 就只需要上面那一条**。Account ID 在控制台地址栏 `dash.cloudflare.com/<这一串>/…` 里。
- 留空 Account ID 时程序会调 `GET /accounts`；这一项官方页面没列权限，保险起见可再加一行 `Account` · `Account Settings` · `Read`。
- 注意：`Workers Scripts Edit` 作用于整个账号，这个 Token 能改该账号下**所有** Worker。所以用专门的 Token、设短有效期；程序自己只操作它创建的 Worker（名字前缀固定）。
- 账号需要先有 workers.dev 子域：控制台 → Workers → 第一次使用时会让你起一个名字（由你自己完成，程序不代办）。

## 11. 实现修订记录（hy4）

用户明确「文档只是建议，不合理不充分的地方自己改」。实现时对本文的调整：

1. **编号冲突**：本文与前端设计都占 13 号；前端设计改名 `14-frontend.md`，本文保留 13，相关引用已更新。
2. **路由测试位置**：worker 编到 WASM，DO 逻辑无法在 native 跑。路由解析抽成 `jita-protocol::coordinator::parse_path` 纯函数，测试放协议层（阶段 1 先写失败用例证明旧行为吞掉动作，再修）。
3. **M3 门槛**：不整体替换，改为新增 sim 端到端门槛，保留原有本地语义门槛。
4. **API 验证**：不用录制响应单元测试，用本地 HTTP 模拟服务端到端跑 `jita cloud`；真实 Cloudflare 账号未提供，部署流程在无 Token 时明确跳过。
5. **DO 初始化**：`LeaseArbiter::new("unknown", ...)` 改为从路径取真实 session id（原设计漏掉的 bug）。
6. **鉴权落地形态**：ed25519 签名规范（待签字节串、ts/nonce 窗口）做成协议层纯函数，节点签名、worker 校验、本地 sim 三方共用同一份实现，避免三处各写一遍。
7. **签名不覆盖请求体哈希**：原设计签名覆盖 body hash，但 worker 入口读完 body 就无法把同一个请求转发给 DO（`Request` 的 body 只能消费一次）。改为签名覆盖 `method + path + ts + nonce`，鉴权信息走 `x-jita-auth` 头，body 完整性由 HTTPS 保证；伪造与重放仍被挡住，且入口无需重建请求。
8. **PoolDO 业务逻辑可测**：`CoordinatorPool`（引导/配对/吊销/nonce 去重）做成 `jita-arbiter` 的纯结构，worker 的 `PoolDo` 只做持久化与分派，本地 sim 复用同一份逻辑，测试在 native 跑。
9. **bootstrap holder 死锁**：DO 首次初始化把 holder 写死 `bootstrap`，而 `renew` 要求 holder 匹配，导致第一个 driver 永远续约失败（阶段 4 端到端测试发现）。新增 `LeaseArbiter::claim`，首个 driver 接管后走正常 renew，worker 与 sim 共用。
10. **ureq 3 的 4xx**：默认把 401/403 当传输错误，节点侧与测试统一用 `http_status_as_error(false)` 的 agent，才能把「被拒」和「不可达」区分开。
11. **节点身份持久化**：原设计说「沿用节点已有的 ed25519 身份」但没说怎么存。实现落 `~/.config/jita/node.key`（0600，64 字节 = ed25519 + x25519 私钥），`NodeIdentity` 加 `from_secret_bytes`/`*_secret_bytes`；部署后用这把公钥调 `/pool/init` 登记首个节点，签名验签才对得上。
12. **worker 包嵌入**：发布流程（CI 产出 WASM 并 `include_bytes!`）尚未接；开发环境 `jita cloud deploy` 用 `--bundle <目录>` 指向 worker-build 产物，没有时明确打印跳过原因，不假装部署成功。
13. **真实账号**：用户未提供 Cloudflare 账号/Token，部署用本地模拟 Cloudflare API 端到端验证请求格式（端点、Authorization、multipart metadata、secret、子域）；真实冒烟仅在 `JITA_CF_TEST_TOKEN` 时运行。
14. **GUI 配置表单**（2026-11-21）：多机页从「只有 Token + 地址」补齐为完整配置——Token（遮蔽/显示/用完即清）、Account ID、Worker 名、Worker 包目录（开发版必需）、API 地址；权限最小清单 + Token 创建页入口；部署/销毁完整参数透传（Token 只走环境变量，不进命令行/日志）；销毁二次确认；部署错误原文展示。真窗口验收见 `docs/story-shots/37`–`39` 与 `docs/desktop-story-report.md`。
15. **空闲会话被 alarm 来回替补**（接多机接力时发现）：driver 只在会话运行时续约，回合结束后租约照样过期，alarm 会把它交给热备，再过 25 秒又交回去，DO 一直被唤醒。新增 `POST /s/{id}/release`：driver 回合正常结束时释放租约，会话变为空闲，`handover` 拒绝替补空闲会话，空闲时不再排 alarm。之后任何已入池节点开始回合时，`renew` 直接接手：同一节点沿用 epoch，换节点 epoch 加 1，并记一条交接事件。`GET /s/{id}` 多返回 `active`。`jita dev coordinator-sim --alarm` 在本地模拟 DO alarm，到期后自动替补，供两节点接力门槛 `m3_two_real_nodes_relay_*` 使用。
