# 夜间报告：按三原则推进 jita（2026-11-23）

分支 `night/principles`，只在本地，没有推送，也没有动 `main`。
分工：Claude 负责架构、写简报、审查、集成和真实环境验收；Codex 负责实现，走 OpenCode Go 的性价比模型，每个工作流一个独立 worktree。

判断标准只有一条（`AGENTS.md`）：这件事是否让 agent 无人值守地跑长任务更稳、更快、更能被另一个 agent 驱动。

## 结论

| 项 | 结果 |
| --- | --- |
| 全量测试 `cargo test --workspace` | 53 个测试程序、275 项测试全部通过，0 失败（在沙箱外运行，podman 用例需要） |
| 门槛 `scripts/verify-milestones.sh all` | 全部通过：m0 3 项、m1 3 项、m2 4 项、m3 10 项、m4 6 项、m5 3 项 |
| 无头构建 `cargo build -p jita --no-default-features` | 通过；`cargo tree` 里没有 iced 和 wgpu |
| 真实 Cloudflare 端到端 | 24/24 通过；替补约 26 秒；测试 Worker 已销毁，账号里没有残留 |
| 真实 OpenCode Go 云端模型 | `deepseek-v4.1-flash` 跑一个最小任务：2 次往返，4.5 秒；主端点不可达时降级到本机 Ollama |
| kwin 真窗口（隔离会话） | 见下文；验收时发现 2 个真 bug，已修 |

## 各工作流

| 工作流 | 原则 | 做了什么 | 门槛测试 |
| --- | --- | --- | --- |
| W0 操作合同 | 接口 | `crates/protocol/src/ops.rs`：`Operation`、`OperationRequest{request_id, actor}`、`OpError`（超时、被拒、需要人、不可达……）、`Event`、`WaitFor`。会话加 `parent`。`may_perform` 规定 agent 不能 `Decide`，也不能 `HandOver` | protocol 单测 |
| W1 截止时间 | 可靠 | GDK 的每个工具调用都有截止时间（默认 120 秒，可用 `JITA_TOOL_TIMEOUT_MS` 改），可以取消；`McpClient` 读取加了超时；shell 改为在 Rust 侧计时 | `m0_stuck_tool_returns_structured_timeout`、`m0_cancelled_tool_returns_structured_cancelled` |
| W2 闸门与权限 | 可靠 + 接口 | `DriverLease` 接进外部副作用闸门：coordinator 不可达时暂停外部操作，内部工作照常；codemode 走完整权限判断；无人值守时，需要人批准的操作返回 `needs_human`，不再全局放行 | `side_effect`、codemode 测试 |
| W3 指标与降级 | 速度 + 可靠 | 每条记录带 `metrics`：总耗时、模型往返次数、工具耗时。provider 失败时降级到本地端点，并写一条 `provider_fallback` 记录。title、summary、compact 用小模型 | `metrics` |
| W4 执行器 + MCP | 接口 | `node/ops.rs` 是唯一的执行入口，GUI、CLI、daemon、MCP 都走它。`request_id` 的结果写进 `ops.jsonl`（fsync），重启后同一个 id 也只执行一次。新增 `jita mcp serve` 和 `jita op` | `m1_mcp_can_do_everything_tui_can`、`m5_` daemon 去重 |
| W5 删减 | 少即是多 | 删掉约 2,100 行：媒体工具、share、artifact/automation、formatter 的条件启用细则、keymap 的 chord 和优先级体系 | 全量测试 |
| W6 界面 | 接口 + 可靠 | 界面只通过执行器做事；200ms 轮询换成 `WaitFor` 订阅，另保留 1 秒兜底刷新。超时、降级、外部操作暂停、指标、子会话都能在界面上看到。侧栏按"需要你处理 / 运行中 / 最近"分组；加了会话顶栏；草稿按会话保存 | GUI 测试 + kwin |
| W7 停止与租约 | 可靠 | `agent-run` 收到 SIGINT 或 SIGTERM 后不再开始新步骤，写一条 `turn_stopped` 后退出。配置了 coordinator 时用真实的 `DriverLease::start` | `m0_sigint_…`、`m3_` 模拟器租约 |

## 真实环境发现并修掉的问题

**Cloudflare（以下问题都是本地模拟测不出来的）**
- 部署时 `migrations` 必须是对象，不能是数组。
- `approve`、`revoke`、`nodes` 原来不签名也能调用。这是鉴权漏洞。
- `set_alarm` 的参数是偏移量，代码却传了绝对时间，结果 alarm 永远不会触发，租约过期后不会替补。
- 占位持有人 `bootstrap` 曾被当成替补候选，租约在它和真实节点之间来回切换。
- 新建的 workers.dev 子域要过一段时间才在各边缘节点生效，期间返回 404 或 1042。

**OpenCode Go**
- 请求必须带 `x-opencode-session` 头和自己的 user agent，否则会被拒绝。

**kwin 真窗口**
- **孤儿进程**：卡住的 `sleep 3600` 到了截止时间后仍在运行。外层截止只是不再等它，没有通知 shell 去杀进程组。修法是把截止时间往下传给 shell，并在停止回合时直接杀掉正在跑的进程组（提交 `d2546df`）。门槛测试原来给 shell 传了它自己的 `timeout`，所以没测出来；现在改为只依赖外层截止，并断言没有残留进程。
- **`Ctrl+.` 停不下来**：输入框聚焦时，iced 把 `Ctrl+.` 当成文字 "." 插入并吞掉了事件，回合照常运行。修法是让带 Ctrl 的按键即使被控件捕获也交给快捷键处理，同时丢掉插进输入框的那个标点（提交 `7bcecc1`）。

## kwin 真窗口验收（隔离会话，脚本模式，不调用云端模型）

截图在 `docs/story-shots/night/`。

| 故事 | 结果 | 证据 |
| --- | --- | --- |
| S1 `Ctrl+N` 新建 | 通过：焦点在标题框，回车即创建 | `s1-ctrl-n-focus-title.png` |
| S2 建好即可输入 | 通过：有顶栏（标题 · local · epoch · 单机），焦点在输入框 | `s2-…png` |
| S3 发消息、看到工具行 | 通过：右对齐气泡、工具行、耗时 1.1s、工具调用 6 次；工作区里确有文件 | `s3-…png` |
| S5 停止 | 修复后通过：按钮停止和 `Ctrl+.` 都能停，结果 `graceful:true`，没有孤儿进程 | `s5-stop-button.png`、`s5-ctrl-period-cancel.png` |
| S7 草稿 | 通过：`kill -9` 窗口后重开，草稿恢复 | `s7-draft-restored-after-kill9.png` |
| S10 daemon 和窗口共存 | 通过：daemon 同时运行，`jita status` 正常 | 命令输出 |
| 卡死工具可见 | 通过：时间线显示一行"⏱ shell 超时 6s · 会话继续"，后续步骤继续执行 | `stuck-tool-structured-timeout.png` |
| 人和 agent 用同一套操作 | 通过：`jita mcp serve` 发出的消息出现在窗口里。同一个 `request_id` 发两次，返回同一个 seq。agent 调 `decide` 被拒（"必须由人决定"）。agent 建的子会话挂在父会话下 | `mcp-message-visible-in-window.png` |
| S4 批准/拒绝 | **没有在真窗口里走**：脚本模式不会触发权限请求。已覆盖的部分：`permission_gui` 测试；执行器 `Decide` 的拒绝路径已在 MCP 上实测 | — |
| S8 `kill -9` 后续跑 | **没有在真窗口里走**；由 `m0_gdk_state_machine_survives_100_kills`、`m0_sigint_…` 覆盖 | — |
| S9 断网 | 整个验收过程都没有联网（脚本模式）；断网门槛由 `m3_` 的 netns 测试覆盖 | — |

## 已知问题和故意没做的

- **批准一次等于以后都允许**：执行器的 `Decide(Approve)` 会写成持久的 `Always` 规则。应该加"仅这一次"。
- **不排队**：同一会话已有回合在跑时，`SendMessage` 返回 `Invalid`。这是有意的，调用方应先 `wait_for SessionIdle`。
- **`WaitFor SessionIdle/Finished` 判定偏宽**：它只看得到本执行器进程里启动的回合；实测中它返回的 seq 是消息本身的 seq。
- **`ops.jsonl` 没有跨进程锁**：两个执行器进程同时处理同一个 `request_id` 时可能各执行一次。副作用完成和 fsync 之间如果崩溃，也有重复的窗口。
- **脚本模式的 `--steps` 是整个会话的总数**：跟进消息在脚本模式下不会再跑步骤。只影响测试，真实模型不受影响。
- **界面上的小问题**：
  - 时间线第一行把 `session_created` 原样显示成 JSON；
  - "已停止"出现两次；
  - 顶栏和底栏各有一个停止按钮；
  - 子会话只缩进 8px；
  - 会话 id 从标题派生（"子任务 A" 的 id 是 `a`）。
- **`m0_cancelled_tool_…` 偏弱**：取消可能发生在 shell 启动之前，所以这个用例没能可靠地证明"取消时杀进程组"。真窗口里的 `Ctrl+.` 验收证明了这一点。
- **单机 `HandOver` 只返回 `Unreachable`**：主动交接没做。多机接力见下文追加一节。
- **安全提醒**：今晚 `~/.codex/config.toml` 的 `env_key` 一度被填成了 key 本身，所以这个 OpenCode key 的明文出现在 Codex 插件的任务日志里。建议到 OpenCode 控制台换一个新 key。

## 追加：多机接力接进 `jita`（2026-11-23 白天）

昨晚的报告没写清楚一件事：节点之间的会话复制只有库和测试，`jita` 本身没有调用。所以当时只有租约裁决能用，替补节点上没有日志、工作区和浏览器状态，没有东西可以续跑。现在这部分接上了：

| 部分 | 做了什么 |
| --- | --- |
| 租约语义 | 租约加"运行中"标记。driver 回合正常结束时释放（`POST /s/{id}/release`），空闲会话不做自动替补，否则 alarm 会让租约在节点间来回跳。任何节点开始回合时，`renew` 直接接手空闲会话：换节点 epoch 加 1，并记交接事件。worker、模拟器、仲裁共用同一份代码 |
| 复制通道 | `repl_live`：driver（agent-run）每写一条记录就经 iroh 推一个批次，带工作区快照、浏览器状态文件和续跑参数，每 3 秒一次心跳。热备（daemon）只接受名册里已批准节点的连接，拒收旧 epoch。双方用节点身份作为 iroh 密钥；默认经 n0 查地址，`peers.json` 地址簿和 `JITA_IROH_LOCAL=1` 用于局域网、离线和本机验收 |
| 接管 | 热备上报副本 seq。driver 安静超过 10 秒时，每 2 秒查一次 coordinator；发现持有人已换成自己，就把副本升级为 driver，按传来的参数续跑 |
| 旧 driver 回来 | 开始回合前先从上一个持有人逐条追平，在分叉点把未推送的旧提交另存为 `<会话>-fork<seq>`。执行器在写用户消息之前就追平 |
| 副本确认 | 外部副作用执行前，等至少一个在线热备确认意图记录（最多 10 秒）；确认不到写 `replica_not_acked` 完成记录，不执行 |
| 截止时间 | coordinator HTTP 客户端原来没有超时，现在每个请求 10 秒；复制请求每个 15 秒 |

**验证**
- 新门槛 `m3_two_real_nodes_relay_after_kill_9_and_old_driver_returns`：模拟 coordinator（带 alarm）加两个真实 `jita` 节点，各有独立的配置和身份。
  - mac 跑到第 4 步时，`kill -9` 掉它的 agent-run 和 daemon。pc 在 24.3 秒后接管，续跑完 10 步。
  - 每步恰好一个完成记录，没有重做。pc 的副本在接管点之前与 mac 逐字节一致。
  - mac 回来后开始新回合：先从 pc 追平，epoch 变为 2，再跑 2 步；最后两边日志逐字节一致。
- 单元测试：真实 iroh 下逐 seq 一致，确认进度正确，未入池节点被拒；旧 driver 回来时在分叉点拆分叉会话；Fetch 追平；浏览器状态文件随批次到达。
- 真实 Cloudflare 冒烟 30/30，新增 6 项：
  - 非持有人释放被拒；
  - 释放后过期 35 秒不被替补；
  - 另一节点接手时 epoch 加 1；
  - 接手后旧 epoch 续约被拒；
  - 测试 Worker 已销毁，账号里没有残留。
- `cargo test --workspace`：54 个测试程序、282 项测试，0 失败；M2、M3 门槛全过；worker 能编译成 WASM；无头构建通过。

**还没验证或没做的**
- **没有在两台真实机器之间跑过**，只在本机上用两个进程直连。经 n0 打洞和中继的路径没测；两个真实 `jita` 节点连真实 Cloudflare 接力也没跑，真实 Cloudflare 只验证了租约接口这一层。
- **"接管后网站不用重新登录"** 只有"状态文件随批次到达"的单元测试，没有用容器里的 Chromium 端到端走过。
- **`replica_not_acked`**（热备在线但不确认）这条路径没有专门的测试。
- **主动交接**（合盖前把租约直接交给指定节点）仍然没做。
- **已知性能和体验问题：**
  - 每推一条记录都重读整个日志，长会话会越来越慢；
  - 执行器追平时持有状态锁，最多会挡住其他操作几秒；
  - 热备往已有工作区还原快照时，会清掉检查点里没有的文件（例如被忽略的 `target/`）。

### 界面

- **时间线：** 换 epoch 的那一行写清楚谁接手、为什么接手。
  - 自动替补："mac 失联 · 已由 pc 接管 · 从 seq 13 继续（epoch 1）"；
  - 换机器开始新回合："mac 接手（上一回合在 pc）"；
  - 追平时拆出分叉："mac 上没推出去的提交已另存为分叉会话 relay-fork13"，丢弃后改为"已丢弃"。
  - 这些信息写在 EpochBarrier 记录里（`driver`、`takeover_from`、`claimed_from`、`forked`），会随复制到所有节点。
- **顶栏：**
  - driver 芯片显示当前 epoch 由哪个节点驱动，不再一律写"本机"；
  - 副本芯片显示"多机 · 热备 pc（本机）"；
  - 本回合有外部操作在没有热备在线时执行，显示琥珀色"当前没有副本"；
  - 分叉会话显示"分叉 · 只在本机"。
- **侧栏：** 分叉会话挂在原会话下，琥珀色提示"丢弃还是继续由你决定"。
- **丢弃分叉：** 新增统一操作 `DiscardFork`，GUI 和 MCP 共用，只能由人执行。日志移到 `discarded/`，不直接删除。想继续分叉，直接在里面发消息即可。
- **修了一个原有 bug：** 主窗口原来只在设置页打开时才去查 coordinator 状态，所以配置了多机，顶栏也一直写"单机"。现在平时每 30 秒查一次。

**kwin 真窗口验收**（隔离会话；两节点环境由脚本搭建：模拟 coordinator 带 alarm，mac 和 pc 两个 daemon）：
- mac 跑到第 3 步时被 `kill -9`，随后在 coordinator 不可达时离线多做了 1 步。pc 在 22.4 秒后接管。
  - pc 窗口里的接管行和顶栏都正确（`relay-pc-takeover.png`）。
- mac 回来开始新回合：先从 pc 追平，epoch 变为 2；离线那一步拆成了 `relay-fork13`。
  - mac 窗口：分叉会话的样子见 `relay-mac-fork-session.png`。
  - 点"丢弃分叉"后，侧栏只剩原会话，时间线标"已丢弃"（`relay-mac-after-discard.png`）。
- 验收中发现并修掉 3 处：
  - 顶栏一直写"单机"；
  - 分叉提示在别的节点上也写"本机"；
  - 当前 driver 换了以后，热备芯片没跟着变。
- **没在真窗口里看到的：** "当前没有副本"芯片，只有界面状态测试（`relay_gui`）覆盖。

## 怎么复现

```bash
cargo test --workspace --no-fail-fast        # podman 用例需要在沙箱外运行
cargo test -p jita --test m3_relay -- --nocapture   # 两节点接力（本机直连，不需要 Cloudflare）
./scripts/verify-milestones.sh all
cargo run -p jita -- mcp serve               # 外部 agent 经 stdio MCP 驱动本机节点
JITA_CF_API_TOKEN=… python3 -I scripts/cf-real-smoke.py target/debug/jita crates/worker/build <账号 ID>
```


## 界面整理（2026-11-23）

反馈「太乱」后按文档 09 的布局重排了主界面，设计记在 `docs/14-frontend.md` 第 2 节开头：

- 去掉顶部状态带；新会话、停止、设置各只剩一个入口（原来新会话两个、停止两个）。
- 顶栏、时间线、输入框对齐到同一正文列（原来时间线贴左、顶栏居中，错位约 90px）。
- 工具调用改成「✓ 名称 参数 …… 结果」一行；替补事件是细线胶囊；检查点移出时间线。
- 分叉会话：标题沿用原会话（「relay（分叉）」，不再露 `-fork13`），顶部说明卡 + 丢弃按钮，
  归入侧栏「需要你处理」。
- 修掉的旧问题：幽灵按钮常态就带底色（iced `Status::Active` 是常态，被当成了按下）；
  `session_created` 元数据以原始 JSON 出现在时间线；单机时「单机」「本机 · epoch 0」重复出现。
- kwin 隔离会话里用两节点接力环境和单机环境各看过一遍，截图 `story-shots/night/tidy-*.png`。
  没在真窗口里看到的：回合进行中的「● 在跑」芯片与停止按钮、待批准卡片、「当前没有副本」芯片、设置弹窗。
