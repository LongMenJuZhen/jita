# Jita

**让 agent 无人值守地、又快又稳地跑长任务的执行环境。**（见[设计原则](docs/00-principles.md)）

Jita 把自己的设备组成一个 agent 环境池。只有一台设备时功能完整可用；有多台时，agent 在池里跑起来像在一台机器上，任一台掉线，另一台在约 30 秒内从最近的检查点接着跑。你在原生客户端上随时看进度、下指令。

> 设计文档在 `docs/`，实现按[里程碑](docs/07-milestones.md)推进。
> 上一版实现（Slint 界面的脚本生成工具）在 git 历史里，最后一个提交是 `1a54956`。

## 快速开始

需要 Rust（stable）+ cargo。单机开箱即用，不需要 Cloudflare、不需要联网。

```bash
cargo run                      # 打开客户端窗口（默认带 GUI）
cargo run -- daemon            # 无头节点，前台运行（Ctrl-C 退出）
cargo run -- status            # 本机会话列表（driver / epoch / last_seq）
cargo run -- cloud status       # 多机接入状态（单机 / coordinator / 名册）
cargo run -- dev coordinator-sim --port 8787   # 本地模拟 coordinator（不依赖 Cloudflare）
cargo run -- agent list                        # 内置/自定义 agent、权限与工具
cargo run -- agent permission list             # 权限规则与待批准请求（allow/deny/reply）
cargo run -- agent permission allow external_directory /tmp/x   # 批准工作区外目录访问
cargo run -- agent permission check --action read --resource .env   # 只判定不询问（effects/allows/denied/unattended）
cargo run -- agent config             # config.toml + 命令级 agent/model 覆盖 + 命名源 catalog
cargo run -- agent show reviewer      # 自定义 agent 定义（含 frontmatter 容错解析）
cargo run -- agent subtask list --dir DIR      # task 工具登记的子任务（run 可真实起子会话）
cargo run -- agent title --session S --dir DIR --model   # 用真实模型生成会话标题
cargo run -- agent config                                  # config.toml 解析结果 + 实际生效的 instructions
cargo run -- agent tools                                   # 全部工具（含精确名 + 主模型可见/命名空间分类）
cargo run -- agent share --session S --dir DIR --format html  # 导出会话日志为本地 HTML/JSON
JITA_INSTRUCTION_CLAUDE=0 cargo run -- agent config       # 关闭 CLAUDE.md 回退（只用 AGENTS.md）
cargo build -p jita --no-default-features   # 无图形依赖的构建（服务器 / 容器）
```

模型提供方两条路任选：环境变量 `JITA_PROVIDER_*`，或客户端里 `Ctrl+Shift+K`
打开「凭据」页可视化配置（保存到 `~/.config/jita/provider.toml`，权限 0600，
不经 Cloudflare；环境变量优先）。本地 Ollama 一键预设（qwen3.5）。没配端点
时 agent 跑确定性脚本循环（不需要模型，适合先跑通 / 故障注入测试）。

instructions：逐级发现 `AGENTS.md`（同目录优先于 `CLAUDE.md`，后者为回退）、
全局 `~/.config/jita/AGENTS.md`（缺失时回退 `~/.claude/CLAUDE.md`）；
`jita agent config` 的 `discovered_instructions` 列出实际生效的文件。

工作区外路径：工具默认只访问工作区内文件；访问外部路径（绝对路径或 `~/...`）需
`external_directory` 权限（默认询问，可用 `jita agent permission allow external_directory <dir>`
持久化批准），路径动作会展开 `~` / `$HOME`。

工具族（阶段 L）：`worktree_create/list/remove`（真实 `git worktree`）、
`artifact_create/read/update/delete`、`automation_create/list/pause/resume/delete`、
`list_mcp_resources`/`read_mcp_resource`/`list_mcp_events`、`models`、`session_read`
都是真实动作，且注册了 opencode 精确名。这些命名空间子工具 `direct=false`，不直接暴露给
主模型（避免撑大小模型工具集），由 `codemode` 编排或按名调用；`codemode` 会真实执行调用
计划并把副作用结果写进会话日志。`jita agent tools` 的 `model_visible`/`namespaced`
字段可核对分流。

工具输出与会话导出（阶段 M）：`config.toml` 的 `[tool_output] max_bytes` 控制截断阈值，
大输出被截断时完整内容落盘到会话目录 `tool-output/`、结果里给出 `output_path` 可回读；
`jita agent share --session S --dir DIR --format html|json` 把会话日志导出成本地
HTML/JSON 文件（自包含、明确不上传云端）。命令模板支持 `$1..$N`（最后一个吞并剩余参数）、
无占位符时自动追加输入。

agent 配置：`~/.config/jita/config.toml`（或 `JITA_CONFIG_DIR`）与项目 `.jita/config.toml`
合并，支持内联 agents/命令、额外 instructions/skills/references、全局权限、default_agent、
写后格式化 formatter（26 个内置格式化器 + 条件启用 + `environment`）、LSP servers；
`jita agent config` 查看解析结果。外部语言服务器二进制
（rust-analyzer 等）与格式化器需本机安装，未配置时明确报错。

自动压缩在 `config.toml` 的 `[compaction]`（`auto`/`max_chars`/`buffer`/`keep`/
`background`）或 `JITA_COMPACT_AUTO=1` 开启后，于「发给模型的请求」边界折叠上下文，
脚本模式与会话日志不受影响（默认关闭）。hooks 为 8 域 15 事件总线，全部事件在真实
动作发生时触发：11 个在 GDK/模型请求循环、`SessionIdle` 在会话结束、
`TitleGenerated`/`SummaryGenerated`/`Compacted`/`PermissionReplied` 在对应 CLI 命令
（命令输出 `hook_events`/`hook_feedback` 可见）；`JITA_AGENT_HOOKS=1` 时在时间线看到
反馈行（含会话结束的「进入空闲」）。

会话目录默认 `~/jita/sessions`（`JITA_SESSIONS_DIR` 可覆盖）。

```bash
# 跑一个 agent 会话（脚本模式，不需要任何模型）
cargo run -- dev script-run --session s1 \
  --dir ~/jita/sessions --workspace ~/jita/ws --steps 5

# 接本地小模型跑真实推理（需要本机 Ollama，如 qwen3.5:0.8b）
JITA_PROVIDER_BASE_URL=http://127.0.0.1:11434 \
JITA_PROVIDER_MODEL=qwen3.5:0.8b \
JITA_PROVIDER_SYSTEM='You MUST call the write_file tool with a relative filename. Never reply with plain text.' \
JITA_PROVIDER_PROMPT='Write the text hello into a.txt using the write_file tool.' \
cargo run -- dev agent-run --session s1 \
  --dir ~/jita/sessions --workspace ~/jita/ws --steps 1 --provider

# 终端里看会话时间线 / 摘要
cargo run -- dev tui    --session s1 --dir ~/jita/sessions
cargo run -- dev replay --session s1 --dir ~/jita/sessions
```

`dev` 是开发与验收子命令（`--help` 里有完整清单），不面向最终用户。

跑全部测试与里程碑门槛：

```bash
cargo test --workspace               # 全量测试
./scripts/verify-milestones.sh all   # docs/07 各里程碑验收门槛
./scripts/verify-milestones.sh list  # 只列门槛与命令
```

## 文档

| 文档 | 内容 |
| --- | --- |
| [设计原则](docs/00-principles.md) | 定位与三条原则：可靠、速度、面向 agent 的接口 |
| [概览](docs/01-overview.md) | 目标与非目标、术语、总体架构、组件划分 |
| [服务模型](docs/10-services.md) | 框架与服务两层，服务契约，三种状态类型 |
| [会话与替补](docs/02-session-and-failover.md) | 会话日志与检查点、租约与自动替补、外部副作用与重做 |
| [浏览器](docs/03-browser.md) | 给 agent 用的浏览器，登录状态跨机器同步 |
| [环境与凭据](docs/04-environment-and-credentials.md) | 容器环境、节点入池、凭据同步 |
| [客户端](docs/05-client.md) | 原生桌面客户端与控制面 |
| [界面设计](docs/09-ui.md) | 客户端的布局、视觉规范、快捷键，附界面稿 |
| [端侧模型服务](docs/06-local-models.md) | 本地小模型、语音转文字、文字转语音、AI 绘图 |
| [里程碑](docs/07-milestones.md) | M0–M5，每步一个可自动化的验收门槛 |
| [未决问题与风险](docs/08-open-questions.md) | 待验证的技术点和已接受的风险 |
| [重整方案](docs/11-restructure-plan.md) | 仓库结构与入口的重整（已执行完毕） |

建议阅读顺序：设计原则 → 概览 → 服务模型 → 会话与替补 → 里程碑，其余按需。

## 一句话架构

项目分两层：**框架**负责在设备之间同步和调度，**服务**干具体的活（agent 会话、本地模型、数据库等）。

- **仲裁者**：只管"谁能写"——租约、节点名册。单机时内置在 `jita` 里；多机时是 Cloudflare 上的 coordinator（Workers + Durable Objects，Rust 编译为 WASM），同一份代码。不存任何会话内容。
- **`jita`**（唯一的用户二进制）：每台节点一个进程，组装框架核心（`jita-core`）、仲裁者（`jita-arbiter`）和各服务（agent 会话基于 goose 的 GDK、端侧模型）；GUI 是 feature，桌面默认开，`--no-default-features` 即无头构建。
- **客户端**：与节点同进程的窗口，或另一台机器上经 iroh 直连。

会话日志、工作区快照、浏览器状态和凭据密文只在你自己的机器之间点对点同步，不上云。

## 代码结构

| crate | 职责 |
| --- | --- |
| `crates/protocol` | 协议类型（会话日志帧、通知、配置契约），可编译到 WASM |
| `crates/arbiter` | 仲裁逻辑（租约、epoch、名册 + 单机本地仲裁 SQLite），native / WASM 同一份代码 |
| `crates/core` | 框架核心：会话日志、恢复、复制、容器、环境、凭据、浏览器状态、外部副作用闸门、配置读写（不依赖 goose） |
| `crates/svc-session` | agent 会话服务（goose 的 GDK：agent 循环、模型客户端） |
| `crates/svc-local-models` | 端侧模型服务（内容寻址仓库、显存调度、iroh 推理转发） |
| `crates/jita` | 唯一的用户二进制：节点 + 可选 GUI（iced 0.14，feature `gui`）；`link`（客户端控制面）、`node`（本机节点 / daemon）、`dev`（验收子命令）、`agent_cli` / `cloud` 命令 |
| `crates/agent` | agent 服务：定义/权限/24+ 工具/提示词/instructions/@引用/命令/skills/压缩/title/summary/todo/8 域 hooks/MCP/config.toml/写后格式化 formatter/stdio LSP 诊断/运行时自动压缩（不依赖 goose） |
| `crates/worker` | Cloudflare Workers + Durable Objects（多机形态的 coordinator：SessionDO + PoolDO） |

多机接入（[设计](docs/13-cloudflare.md)）：`jita cloud deploy|status|disconnect|destroy`，或客户端里 `Ctrl+Shift+M` 打开「多机」页。Cloudflare API Token 只在内存，不落盘；`coordinator.toml` 与节点身份 `node.key` 都是本机 0600 文件。单机用户不需要这些。

## 许可证

[GPL v3](LICENSE)
