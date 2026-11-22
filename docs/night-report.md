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
- **单机 `HandOver` 只返回 `Unreachable`**：多机交接没做。
- **安全提醒**：今晚 `~/.codex/config.toml` 的 `env_key` 一度被填成了 key 本身，所以这个 OpenCode key 的明文出现在 Codex 插件的任务日志里。建议到 OpenCode 控制台换一个新 key。

## 怎么复现

```bash
cargo test --workspace --no-fail-fast        # podman 用例需要在沙箱外运行
./scripts/verify-milestones.sh all
cargo run -p jita -- mcp serve               # 外部 agent 经 stdio MCP 驱动本机节点
JITA_CF_API_TOKEN=… python3 -I scripts/cf-real-smoke.py target/debug/jita crates/worker/build <账号 ID>
```
