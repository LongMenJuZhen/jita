# CLAUDE.md

本仓库正在按 `docs/` 里的设计从零重写：把自己的设备组成一个 agent 环境池
（每节点一个 `jita` 进程；单机时仲裁者内置，多机时是 Cloudflare coordinator）。
项目分两层：框架（同步与调度）和服务（agent 会话、本地模型、数据库等）。
上一版实现（Slint / Tauri 的脚本生成工具）只保留在 git 历史里（提交 `1a54956` 及之前），不要参考或恢复它。

## 先读

1. `docs/00-principles.md`：定位与三条设计原则（可靠、速度、面向 agent 的接口），取舍时按它判断。
2. `docs/01-overview.md`：目标与非目标、术语、总体架构、组件划分。
3. `docs/10-services.md`：框架与服务两层、服务契约。
4. `docs/02-session-and-failover.md`：会话日志、检查点、租约、自动替补、外部副作用与重做规则。这是正确性的核心。
5. `docs/07-milestones.md`：按 M0 → M5 的顺序实现，每步先过验收门槛再进入下一步。
6. `docs/11-restructure-plan.md`：仓库结构与入口的重整方案（已执行完毕）。

做客户端时以 `docs/09-ui.md` 和 `docs/ui/mockups/tokens.css` 为准，界面稿在 `docs/ui/`。其余文档（03/04/05/06/08）按需查阅。设计和实现冲突时，先改文档并说明理由，不要让代码悄悄偏离文档。

## 约束

- 我们自己写的程序全部用 Rust：`jita`（节点 + GUI，iced 0.14 的 `gui` feature，`--no-default-features` 即无头构建）、worker（workers-rs 编译为 WASM）。agent 在容器里用的工具不受此限。
- agent 循环、模型客户端、对话压缩用 goose 的 GDK（`goose-agent`、`goose-providers`、`goose-context-management`），锁定精确版本。
- 会话日志的外层格式自己定义，goose 的 `Message` 只作为记录里的内容。
- 会话内容、工作区快照、浏览器状态、凭据只在节点之间点对点同步，不能经 Cloudflare 存储。
- 单机必须完整可用：不配置 Cloudflare、断网时，除云端模型和替补外全部功能正常。Cloudflare 只在多机时需要。
- 框架核心（`jita-core`）不依赖任何具体服务，尤其不依赖 goose；goose 只出现在 `jita-session`。
- 每个工具调用都有截止时间，超时、断连返回结构化错误，不能让会话无限等待。
- GUI、TUI、MCP 共用 `crates/protocol` 里的一套操作定义，不为某个外壳单独写操作逻辑。
- 仲裁逻辑（`jita-arbiter`：租约状态机、epoch、名册、单机本地仲裁 + SQLite）不依赖运行时，单机编进 `jita`、多机编译成 WASM（`jita-worker`）。
- 每个里程碑的验收门槛要做成可自动运行的测试（故障注入：`kill -9`、断网、重启 coordinator），按测试名前缀 `m0_`…`m5_` 分组，入口 `scripts/verify-milestones.sh`。
- agent 功能对照 opencode 见 `docs/15-agent-features.md`：`jita-agent` 提供内置/自定义 agent、权限闸门、工具注册表、system prompt、@ 引用、命令、skills、压缩/标题/摘要、hooks、MCP；`jita agent list|show|tools|run|title|summary|compact`，GUI 里 `Ctrl+Shift+A` 切换、Tab 循环切换、`@` 补全、权限/todo/hooks 卡片；agent 级 `model/temperature/top_p/steps` 覆盖 provider，hooks 在 GDK `call()` 里真实触发；`jita agent permission …`（once/always/reject 持久化）、`jita agent subtask …`（真实子会话）、`title/summary/compact --model`（接真实模型）；`config.toml`（内联 agents/命令、额外 instructions/skills/references、全局权限、formatter/LSP、`jita agent config`）、写后格式化、stdio LSP 诊断客户端与 `lsp-diagnostics` 工具；8 域 hooks 事件总线（域过滤注册/触发）、运行时自动压缩（provider 请求边界折叠、脚本零回归、config.compaction 驱动）；instruction 发现语义对齐 opencode（AGENTS.md 优先 / CLAUDE.md 回退 / 全局 `~/.claude/CLAUDE.md` 回退 / global 先渲染 / `jita agent config` 的 `discovered_instructions` 可见证据）；`external_directory` 路径权限动作接线（越界路径默认询问、批准后放行、`~`/`$HOME` 展开、`safe_path` 越界拦截、option 透传）；工具族真实化（worktree/artifact/automation/mcp 精确名子工具做真实动作，非契约返回）、
opencode 精确名对齐、`Policy.direct` 分流（命名空间子工具不进主模型清单、由 codemode 编排）、
`codemode` 按调用计划逐个真实执行；`config.tool_output` 截断落盘 + `output_path`、
`jita agent share` 本地导出 HTML/JSON、命令模板 `$N` 吞并/自动追加 input；formatter 全量对齐 opencode `builtins.ts`（26 内置 + `FormatterEnable` 条件启用 findUp/依赖/`--help` + `BUN_BE_BUN` environment）；hooks 15 事件全量运行时触发（`SessionIdle` 会话循环结束、title/summary/compact/permission-reply CLI fire 对应事件、`hook_events` 可见）；权限细则对齐 opencode `core/permission.ts`（`allows`/`assertNotDenied` 只判定不询问、`Blocked` 结构化拒绝带 rules/reason、多资源求值取最严、`Unattended` 无人值守、`ignoresCase`、`jita agent permission check` 可核对）；命令系统细则对齐（`{command,commands}` 双目录发现、命令级 agent/model 覆盖 switchAgent/switchModel、`config.shell` + combineOutput、references `~` 展开/hidden/description）；agent frontmatter v2 解析细则（frontmatter sanitize 容错、`expandPermissions` 只对 pathActions 展开 `~`/`$HOME`）（文档 15 阶段 A–R）；阶段 S 第一批接线 config 声明式字段（username/timezone 注入 environment、tool_output.max_lines 按行截断、worktree.directory、snapshots 开关字段），为**暂停检查点、非完整阶段**；同期补齐 GUI「多机」页 Cloudflare 配置（Token/Account/Worker/包目录/API 地址、部署/销毁二次确认、错误原文），真窗口截图 `docs/story-shots/37`–`41`；设置为 Codex 风格两栏弹窗（左分类+搜索、右详情、×/遮罩关闭），新建会话内联在主区域、关闭窗口隐藏到 KDE 托盘；快捷键为 Zed 风格 `keymap.json`（context/chord/平台块/`null` 禁用/优先级/冲突/1 秒前缀等待），设置页可查看与打开（Linux `Ctrl+*`、macOS `⌘`）。工作副本干净且全绿（文档 15 阶段 A–S 进行中）。
- 多机链路见 `docs/13-cloudflare.md`：`jita cloud deploy|status|disconnect|destroy`、`jita dev coordinator-sim`（本地模拟，不依赖 Cloudflare）、`Ctrl+Shift+M` 多机页。Cloudflare API Token 只在内存；`coordinator.toml` / `node.key` 本机 0600。

## 仓库结构

Cargo workspace 当前实际的 crate 划分：

- `crates/protocol`（`jita-protocol`）：节点、仲裁者、客户端共用的协议类型（不依赖 tokio，可编译到 WASM）；客户端通知与 `ProviderSettings` 配置契约。
- `crates/arbiter`（`jita-arbiter`）：仲裁逻辑（租约状态机、epoch、名册、`LocalArbiter` 单机本地仲裁 + SQLite），native 与 WASM 同一份代码。
- `crates/core`（`jita-core`）：框架核心——会话日志、恢复、复制、容器、环境、凭据、浏览器状态、外部副作用闸门、provider 配置读写（`config`）。**不依赖 goose，不包含具体服务**。
- `crates/svc-session`（`jita-session`）：agent 会话服务（`goose-agent` / `goose-providers` / 模型客户端）。
- `crates/svc-local-models`（`jita-local-models`）：端侧模型服务（无状态：内容寻址仓库、显存调度、iroh 推理转发）。
- `crates/jita`（`jita`）：**唯一的用户二进制**——节点（`daemon` / `status`）+ 可选 GUI（feature `gui`，`--no-default-features` 即无头构建）；`dev/` 收开发与验收子命令，`link/` 客户端控制面（iroh 直连），`node/` 本机节点。
- `crates/worker`（`jita-worker`）：Cloudflare Workers + Durable Objects，多机形态的 coordinator。

具体划分可以调整，调整后同步更新本文件。
