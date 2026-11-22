# 15 · agent 功能对照与实现

> 目标：以 opencode（anomalyco/opencode v2.3.0）为参考，但按第 0 节的三原则取舍；
> W5 后不再追求逐项对齐。
> 本文是功能对照与实现索引；正确性核心仍遵守 [02](02-session-and-failover.md)。
> 研究方式：浅克隆 `https://github.com/anomalyco/opencode` 到 `/tmp/opencode-ref`，
> 读 `packages/core/src/{agent,permission,tool,session,command,skill,reference}*` 与
> `packages/schema/src/{agent,config/agent,permission,config/command}*`。

## 0. 取舍原则

按 `docs/00-principles.md` 的三条原则判断：一项功能如果既不让无人值守长任务**更稳**、
**更快**，也不让它**更能被 agent 驱动**，而且维护成本明显，就不做；已经存在的此类功能
予以删除。本文对照表里仍会保留 opencode 的原始能力名，用来解释差异，但 jita 侧已删除的
条目会明确标注「已删除（理由：与三原则无关、维护成本高）」。

W5 删除了：媒体生成工具、`jita agent share` 本地导出、`artifact_*`/`automation_*`
命名空间真实动作（含仅为它们存在的顶层登记工具）、formatter 的条件启用细则，以及 GUI
keymap 的 chord/context/平台块/优先级与冲突检测。保留 `worktree_*`、`session_read`、
`todo`、`task`/subagent、写后格式化机制与配置覆盖，以及一张平铺的快捷键表。

## 1. 功能对照

| 类别 | opencode | jita 实现 |
| --- | --- | --- |
| 内置 agent | `build`（默认 primary）、`plan`（只读 primary）、`general`、`explore`（subagent）、`title`/`summary`/`compaction`（hidden） | `jita_agent::definition::builtins()` |
| 自定义 agent | `{agent,agents,mode,modes}/**/*.md` + frontmatter：`description`、`mode`(subagent/primary/all)、`model`/`variant`、`temperature`、`top_p`、`prompt`/`system`、`tools`、`permission`、`steps`/`maxSteps`、`hidden`、`color`、`disable`/`disabled`、`options`；`{mode,modes}` 强制 primary、`model#variant`、v1/v2 混合兼容、未知字段归 options、frontmatter 容错 sanitize（未加引号冒号/前置 tag 转 block scalar）、`expandPermissions` 只对 pathActions 展开 `~`/`$HOME`；配置 `default_agent` | `definition::load_markdown` / `split_frontmatter` / `sanitize_frontmatter` / `discover`（`~/.config/jita/agent/`、项目 `.jita/agent/`、`agent|agents|mode|modes`） |
| agent 选择 | Tab 切换、`@general` 提及、hidden 不进补全 | `jita agent list|show|run`、GUI Tab / `@`、composer |
| 权限 | `Rule{action,resource,effect}`、last-match 通配、默认 4 条 + `external_directory ask`；`once/always/reject`；路径动作 `~`/`$HOME` 展开、越界询问批准后放行；**多资源求值取最严**（对齐 `evaluateInput`）、`allows`/`assertNotDenied`（只判定不询问）、`Blocked`（结构化拒绝带 rules/reason）、`Unattended`（**设置即表示无人可批准：ask 不得自动放行，统一返回 `needs_human`**；持久化的 `always` allow 仍生效）、`ignoresCase`（darwin）、`save`/`always` 批量放行；`jita agent permission check` 可核对 | `jita_agent::permission` + `tools::ToolContext.safe_path` + GDK `call()` 权限闸门（deny 日志带 Blocked）+ `tools::codemode` 逐子调用权限判断 |
| 工具（核心） | `shell`、`read`、`write`、`edit`、`patch`、`glob`、`grep`、`webfetch`、`websearch`、`file-diff` | `tools::fs` / `tools::web` / `tools::shell` |
| 工具（会话/规划） | `todo`(todowrite/todoread)、`question`、`task`/`subagent`、`skill`、`session-search`、`artifact`、`automation` + 真实动作子工具 `artifact_create/read/update/delete`、`automation_create/list/pause/resume/delete`、`session_read` | `todo`/`question`/`task`/`skill`/`session-search`/`session_read` 由 `tools::meta` / `tools::actions` 实现；`artifact`/`automation` 及全部 `artifact_*`/`automation_*` 子工具**已删除（理由：与三原则无关、维护成本高）** |
| 工具（其它） | `image-generate`(精确名 `experimental_image_generate`)、`video-generate`(`experimental_video_generate`)、`mcp-resource`、`mcp-events`、`opencode`、`codemode` + `opencode` 命名空间真实动作 `worktree_create/list/remove`、`models`、`list_mcp_resources`/`read_mcp_resource`/`list_mcp_events` | `mcp-resource`/`mcp-events`/`opencode`/`codemode`/`worktree_*`/`models`/`list_mcp_*`/`read_mcp_resource` 由 `tools::meta` / `tools::codemode` / `tools::actions` 实现；媒体生成工具**已删除（理由：与三原则无关、维护成本高）** |
| 工具 direct 分流（阶段 L） | 对齐 v2.3.0 `core/tool.ts` 的 `snapshot(permissions)` 与 codemode 工具的 `direct` 分流（该 tag 的 `schema/tool.ts` 无 `hidden` 字段）；命名空间/codemode 子工具 `direct=false`，不进主模型清单，由 codemode catalog 编排或按名调用（既保持小模型工具集稳定，又不丢精确名） | `tools::Tool::direct` / `Registry::model_descriptors` / `AgentRuntime::descriptors` / `jita agent tools` 分类输出 |
| `codemode`（阶段 L/W2） | opencode 执行模型写的 TypeScript；Rust 版不引入 JS 运行时，改为**按调用计划逐个真实执行**工具（含命名空间子工具），结果随完成记录写日志；每个子调用与直接调用走**同一套**权限判断（含 Ask、按路径资源、external_directory），Ask/needs_human 不执行 | `tools::codemode`（真实执行，非仅返回契约） |
| 系统提示 | 环境信息 + instructions（`AGENTS.md` 优先、`CLAUDE.md` 回退、全局 `~/.claude/CLAUDE.md` 回退、`instruction` 配置 + config.instructions 路径/glob/URL、global 先渲染） + agent system | `prompt::system_prompt` / `system_prompt_with_extra` / `instruction`（`prefer_agents`/`discover_with_home`） / `config` |
| 上下文 | compaction（压缩，含运行时自动压缩 auto/buffer/keep/background）、title（3–5 词标题）、summary（PR 式摘要） | `session::compaction` / `title` / `summary` / `CompactionSettings` / `compact_view`；`ProviderInference::infer` 请求边界折叠 |
| 命令 | `/command` markdown：`description`、`agent`/`model`（覆盖 switchAgent/switchModel）、`template`、`subagent`/`subtask`；模板 `$ARGUMENTS`、`$1..$N`（末位吞并）、无占位符自动追加 input、`!`shell`（按 `config.shell` 选 shell + combineOutput）、@file；`{command,commands}/**/*.md` + config.commands 内联定义 | `command`（双目录发现 / `render_with_shell` / 命令级覆盖）+ `config::inline_commands`（GUI/CLI 合并，`jita agent config` 的 `command_overrides` 可见） |
| skills | `SKILL.md`（`name`、`description`）、`skill://` URI、`skill` 权限 | `skill` |
| 引用 | `@file`、`@dir`、`@agent`、`@skill` 展开；config.references 命名 local/git 外部上下文源 | `reference::expand` / `expand_with_sources` / `config::reference_sources` |
| todo | 会话内待办列表（pending/in_progress/completed/cancelled） | `todo` |
| MCP | MCP servers → 工具与资源；stdio JSON-RPC 客户端（`initialize`/`tools/list`/`tools/call` + mock server 端到端测试）；运行时工具链消费 `mcp.json` 静态声明（不 spawn 进程，见第 6 节如实说明） | `mcp` |
| hooks | `tool.execute.before/after`、permission、compaction、title、`session.idle`；`session`/`tool`/`permission`/`shell`/`aisdk` 等域与域过滤注册 | `hooks`（8 域 15 事件，`HookDomain`/`register`/`has`/`fire`）+ **15 事件全量运行时触发**：11 个在 GDK/provider、`SessionIdle` 在会话循环结束、`TitleGenerated`/`SummaryGenerated`/`Compacted`/`PermissionReplied` 在对应 CLI 动作；`GdkReport.hook_events` / 命令输出 `hook_events`/`hook_feedback` 可见 |
| 模型 | agent 级 `model`/`variant`/`temperature`/`top_p`、`request` headers/body | `definition` + `jita-session::provider` |
| 输出 | 截断、metadata、diff | `tools::ToolResult` |
| 写后格式化 | `core/formatter/builtins.ts` **26 个**内置格式化器，按扩展名匹配 + 条件启用（findUp `package.json` 依赖 / `biome.json` / `.clang-format` / `.ocamlformat` / `composer.json` / `ruff.toml`、`air`/`uv` 的 `--help` 探测）+ `BUN_BE_BUN` environment + `$FILE` 模板，写后自动跑 | 保留写后格式化机制与 `config.formatter` 的 `disabled`/`command`/`extensions` 覆盖；内置只留 `gofmt`/`prettier`/`ruff`/`rustfmt`，命令存在即用。条件启用细则（findUp 依赖探测、`--help` 探测、`BUN_BE_BUN`、`environment`）**已删除（理由：与三原则无关、维护成本高）** |
| LSP 诊断 | `config.lsp` servers（`command`/`extensions`/`env`/`initialization`/`disabled`）→ diagnostics | `lsp::LspClient`（stdio、`Content-Length` 帧、initialize→didOpen→publishDiagnostics→shutdown）+ `lsp-diagnostics` 工具 |
| 配置 | `config.toml`：`default_agent`/`model`/`permissions`/`agents`/`commands`/`instructions`/`skills`/`references`/`formatter`/`lsp` + 声明式字段（`watcher`/`plugins`/`mcp`/`compaction`/`worktree`/`warming`/`websearch`/`tool_output`/`media`/`share`/`snapshots`/`experimental`） | `config::AgentConfig`（全局→项目合并，`JITA_CONFIG_DIR` 覆盖）+ `jita agent config`；`share`/`media`/`experimental` 字段**已删除（理由：与三原则无关、维护成本高）** |

## 2. 分层

- 新 crate `crates/agent`（`jita-agent`）是**服务**：agent 定义、权限、工具、提示词、压缩、命令、skills、引用、todo、hooks、MCP 桥。
- 不依赖 goose；`jita-session`（svc-session）把它接进 GDK 的 `ToolProvider` 与 system prompt，
  保持会话日志的意图/完成记录与重做规则（文档 02）不变。
- `jita`（二进制）提供 `jita agent …` 命令与 GUI 里的 agent 选择 / 权限卡片 / @ 补全。
- 框架核心（`jita-core`）不依赖 `jita-agent`；agent 只单向依赖 core / protocol。

## 3. 目录约定

```
~/.config/jita/agent/<name>.md        自定义 agent（也可项目 .jita/agent/）
~/.config/jita/command/<name>.md      自定义命令
~/.config/jita/skill/<name>/SKILL.md skills
AGENTS.md / CLAUDE.md                 instructions（项目与家目录逐级发现）
```

## 4. 实现阶段（每阶段一个提交，`cargo test --workspace` 全绿）

1. **A 定义与权限**：crate 骨架、`AgentInfo`/frontmatter/内置 agent/发现、权限规则与求值。
2. **B 工具系统**：`Tool` trait + `Registry` + 上表全部工具（真实可执行，输出截断/元数据）。
3. **C 会话增强**：system prompt、instructions、@ 引用、命令、skills、compaction/title/summary、todo、hooks、MCP 桥。
4. **D 接入**：svc-session 的 ToolProvider/system prompt/agent 选择；`jita agent` 命令；GUI（Tab/@、权限卡片、todo）。
5. **E 文档与验收**：全量测试、真窗口（kwin-mcp）验收、文档同步。
6. **F 运行时接线与 GUI 完整性**：hooks 在 GDK `call()` 里真实触发（tool.before/after、permission.ask），
   agent 级 `model`/`variant`/`temperature`/`top_p`/`steps`/`request_headers`/`request_body`
   覆盖 provider 与推理步数；GUI 补 Tab 切换主 agent、`@` 补全（hidden 不进补全）、
   权限卡片、todo 看板、hooks 反馈行。
7. **G 交互闭环**：权限批准闭环（`once`/`always`/`reject` 持久化到
   `~/.config/jita/permission.json`，`jita agent permission list|allow|deny|remove|reply`，
   GUI 权限卡片「总是允许」按钮，重启/新会话加载规则后放行）；
   `task` 工具登记子任务到 `subtasks.jsonl` + `jita agent subtask list|run` 真实启动子会话；
   `title`/`summary`/`compact` 用 `--model` 接 OpenAI 兼容端点（未配置显式 fallback）。
8. **H 配置层与格式化/LSP**：`config.toml` 全局→项目合并（内联 agents/commands、额外
   instructions/skills/references、全局 permissions、default_agent/model）；写后格式化
   formatter（内置表 + 自定义）；stdio LSP 诊断客户端 + `lsp-diagnostics` 工具；
   `jita agent config` 可见入口；CLI/GUI/运行时全部接线，对照表第 1 节全部条目坐实。
9. **I 运行时自动压缩与域化 hooks**：`config.compaction`（auto/max_chars/buffer/keep/
   background）驱动运行时自动压缩——只在 `ProviderInference::infer` 的「发给模型请求」
   边界折叠，日志/状态机语义不变；脚本模式（依赖 conversation 计数推进）完全不折叠、
   零回归不死循环。hooks 升级为 8 域 15 事件（session/message/permission/tool/shell/
   file/command/model）的域化总线，`register`/`has`/`fire` 按域分发，GDK 的
   SessionCreated/MessageUpdated/PermissionReplied/FileEdited/CommandExecuted/ShellEnv
   与 provider 的 ModelRequest/ModelResponse/Compacted 全部真实触发。
10. **J instruction 发现语义对齐**：`core/instruction-discovery.ts` 的
   `preferAgents`（同目录有 AGENTS.md 就不读 CLAUDE.md）、`filenames`（claude 开关）、
   全局 `~/.claude/CLAUDE.md` 回退、global→nearest→farthest 渲染顺序；
   `jita agent config` 的 `discovered_instructions` 让实际生效文件可见。
11. **K external_directory 权限接线与安全修复**：`external_directory` 此前是对照表
   虚标——`safe_path` 对绝对路径（哪怕 `/etc/passwd`）只要不含 `..` 就放行。阶段 K
   接线 `permission::external_directory`（展开 `~`/`$HOME`、词法越界判断、默认 `ask`
   规则）、`safe_path` 越界拦截 + `allow_external` 授权、GDK `call()` 越界改用
   `external_directory` 动作询问（放行后传 `allow_external`）、`write` 工具获批后直接写
   外部路径；`AgentInfo.options`（agent 级 provider 参数）透传到 `model_overrides`。
12. **L 工具族真实化 + 精确名对齐 + Policy.direct**：阶段 A–K 的 `opencode`/`artifact`/
    `automation`/`mcp-*` 只返回元信息或登记一条记录，是虚标。阶段 L 对照 opencode
    `tool/plugin/{opencode,artifact,automation,session-search,mcp-resource,mcp-events}.ts`
    新增 `tools/actions.rs`：worktree 走真实 `git worktree`（create/list/remove，纯本地）、
    artifact/automation 走 `.jita/` 文件 CRUD / enabled 状态机、mcp 精确名复用现有桥、
    `models`（离线本地清单）、`session_read`；注册 17 个真实动作 + `experimental_*` 精确名别名。
    对齐 `Policy.direct`：命名空间子工具 `direct=false` 不进主模型清单（消除把 49 个工具
    塞给 0.8b 小模型导致的 M0 回归），由 codemode catalog 编排——`codemode` 从「只返回
    计划」升级为**真实执行计划**（消除虚标）。`jita agent tools` 输出 `model_visible`/
    `namespaced` 分类作可见证据。
13. **M 纯本地 config 能力接线 + 命令模板细则**：阶段 L 精确化第 5 节时如实标注
    `tool_output`/`share` 等为「纯本地可做、尚未接线」，阶段 M 兑现：
    `config.tool_output.max_bytes` 驱动 `output_limit`，`Registry::execute` 截断时把完整
    输出落盘到 `session_dir/tool-output/` 并返回 `output_path`（对齐 opencode
    `core/tool-output.ts` 的输出保留 + outputPath）；`jita agent share` 把 `*.hlog` 导出
    成本地 HTML/JSON 文件（自包含深色时间线，明确标注不上传云端）；命令模板对齐
    `core/config/plugin/command.ts:177-191`——`$1..$N` 最后一个占位符吞并剩余参数、
    无占位符自动追加 input、`$10` 等多位占位符不被 `$1` 前缀误伤（单次扫描展开）。
14. **N formatter 子系统全量对齐**：对照 opencode `core/formatter/builtins.ts`，内置表从
    11 个扩到精确 **26 个**（gofmt/mix/oxfmt/prettier/biome/zig/clang-format/ktlint/ruff/
    air/uv/rubocop/standardrb/htmlbeautifier/dart/ocamlformat/terraform/latexindent/gleam/
    shfmt/nixfmt/rustfmt/pint/ormolu/cljfmt/dfmt），并实现 opencode 的**条件启用**语义
    （`FormatterEnable`：`Executable` / `ConfigFiles` findUp / `ConfigContains` 依赖探测 /
    `HelpContains` / `HelpSucceeds` / `Any` 组合）+ per-entry `environment`（`BUN_BE_BUN=1`）
    传给格式化器进程；`FormatterSpec` 补 `enable`/`environment` 字段（serde default 零回归）。
15. **O hooks 15 事件运行时全量触发**：对照表此前声称「15 事件运行时触发」是虚标——
    `PermissionReplied`/`SessionIdle`/`TitleGenerated`/`SummaryGenerated` 只在枚举与单测、
    运行时从不 fire。阶段 O 补齐接线：`run_gdk` 会话循环结束 fire `SessionIdle`；
    `jita agent title/summary/compact` fire `TitleGenerated`/`SummaryGenerated`/`Compacted`、
    `jita agent permission reply` fire `PermissionReplied`（`hooks::fire_standalone` 独立入口）；
    新增 `LifecycleHook` 给这 4 类事件可见反馈。`GdkReport.hook_events` 与命令输出
    `hook_events`/`hook_domain`/`hook_feedback` 作可见证据；默认不写额外日志（M0–M5
    final_seq 不变），`JITA_AGENT_HOOKS=1` 时 `SessionIdle` 反馈落盘，tui/GUI 可见。
16. **P 权限细则对齐（B3）**：对照 v2.3.0 `core/permission.ts`，补齐纯逻辑细则并接入运行时：
    `Blocked` 结构化拒绝（对齐 `BlockedError` 的 rules/reason）、`allows`/`assert_not_denied`
    （只判定不询问）、`effects_for` **全部资源求值取最严**（此前 `ask` 只看第一个资源，
    是真缺口）、`ask_with_unattended`（`Unattended` 无人值守，CI/automation 不挂住）、
    `evaluate_many_case`（`ignoresCase` darwin 大小写）。GDK `call()` 拒绝分支把 `Blocked`
    的 rules/reason 写进 `permission_denied` 日志，并支持
    `JITA_PERMISSION_UNATTENDED`；`jita agent permission check` 输出
    effects/allows/denied/blocked/unattended 作可见证据。保存规则 `always` 批量覆盖
    request 全部资源（对齐 opencode）。阶段 P 最初把环境变量值解释为 `allow|deny`，
    W2 已修正为安全语义（见第 19 条），不再存在全局放行开关。
17. **Q 命令系统细则（B4/B9）**：对照 opencode `core/config/plugin/command.ts` 与
    `core/config/plugin/reference.ts`，补齐命令级 `agent`/`model` 覆盖（此前 `Command`
    有字段但 GUI 从不接线——真缺口）：GUI `/` 命令下发时把 `cmd.agent` 覆盖 `agent_id`
    （switchAgent）、`cmd.model` 经 `NodeHandle::start` 注入 `JITA_PROVIDER_MODEL`
    （switchModel）；`render_with_shell` 按 `config.shell` 选 shell 并 combineOutput
    （stdout+stderr）；`discover` 支持 `{command,commands}` 双目录 + decode 失败告警跳过。
    `jita agent config` 输出 `command_overrides`/`reference_catalog` 作可见证据；
    config.references 的 `~`/`$HOME` 展开 + `hidden`（不进补全）/`description` 接线。
    附带修复验收可靠性：`RemoteState::execute` 改为单次 `write_all` 原子写整行、
    `already_done`/`counts` 跳过被 SIGKILL 打断的半行残缺帧（对齐文档 02 残缺帧
    容错）——此前全量并行跑时 M3 failover 偶发 `EOF while parsing`，连跑 2 次
    `cargo test --workspace` 稳定全绿。
18. **R agent frontmatter v2 解析细则（B5）**：对照 opencode `config/markdown.ts` +
    `config/plugin/agent.ts`：`split_frontmatter` 在 YAML 解析失败时用
    `sanitize_frontmatter`（把含未加引号冒号 / 前置 `[Tag]` 的值改写为 block scalar
    `|-`）容错重试，避免整个 frontmatter 被丢弃；`parse_rules` 对 pathActions
    （read/edit/external_directory）规则资源展开 `~`/`$HOME`，bash 等 shell 文本
    不改写（对齐 `expandPermissions`）。`jita agent show` 可见证据。
19. **W5 删减**：删除 media 生成工具、`jita agent share` 导出、`artifact_*`/`automation_*`
    命名空间真实动作（含仅为它们存在的顶层登记工具）、formatter 条件启用细则，以及 GUI
    keymap 的 chord/context/平台块/优先级与冲突检测。保留 `worktree_*`、`session_read`、
    `todo`、`task`/subagent、写后格式化机制与配置覆盖、平铺快捷键表。理由见第 0 节。
20. **W2 外部副作用闸门接租约 + 权限不绕过**：
    - `SideEffectGate` 的租约来源改为 `LeaseGuard`，可直接读取 `DriverLease` 的只读
      `LeaseStatusHandle`（热路径不联网）。`external_allowed()==false` 时 gate 返回
      `{"error":{"kind":"external_paused","reason":"..."}}`，**不写意图、不写完成记录**；
      epoch 失效 / 非 driver 返回 `lease_invalid`，缺热备确认返回 `replica_not_acked`。
      单机 `DriverLease::local` 仍恒允许，行为不变。
    - GDK 的外部副作用分支（`external_push` / `send_message`）在**写意图之前**检查租约；
      暂停时只写 `external_paused` 的 ClientInstruction，不留下可被重启恢复流程重做的
      外部意图；内部工具照常执行。
    - codemode 的每个子调用都按实际工具动作、`filePath`/`path` 资源与
      `external_directory` 判定走完整权限闸门；Ask 子调用不执行并在结果里返回结构化
      待批准信息，Deny 仍整体拒绝。
    - `JITA_PERMISSION_UNATTENDED` 只表示「当前无人可批准」，值不再有 `allow` 的全局
      放行含义。无人值守时仍为 ask 的操作与外部副作用一律返回结构化 `needs_human`，
      agent 可以继续处理其他工作；用户通过 `always` 持久化的 allow 规则照常放行。

## 5. 与 opencode 的差异（有意保留）

- 工具名 `write_file` 作为 `write` 的别名保留（jita 既有会话日志与验收依赖它）；
- 所有工具默认在**工作区内**执行；工作区外路径需 `external_directory` 权限批准
  （默认 `ask`，可 `jita agent permission allow external_directory <dir>` 持久化放行），
  外部副作用仍走文档 02 的意图记录 + 权限系统，并在写意图前检查 coordinator 租约：
  租约降级到不可外部操作时返回结构化 `external_paused`，内部工作继续；
- 单机断网可用：`webfetch`/`websearch` 在无网络时明确报错而不挂住；媒体生成工具已删除；
- 会话真相仍在 `*.hlog`；compaction/title/summary 的输出也写进日志，替补后不用重算。
- LSP：实现了完整的 stdio LSP 客户端与 `lsp-diagnostics` 工具，但**外部语言服务器二进制**
  （rust-analyzer/gopls/tsserver…）需要用户本机安装并在 `config.lsp` 声明；未配置时明确报错。
- formatter：保留写后格式化机制与用户覆盖；内置只留 `gofmt`/`prettier`/`ruff`/`rustfmt`，
  命令存在即用，机器上没装对应二进制就跳过（不静默改文件）。opencode 式的条件启用细则
  （findUp 依赖探测、`--help` 探测、`BUN_BE_BUN`、per-entry `environment`）已删除。
- config.references 的 `git` 源只保留解析，不做 clone（需网络 + 凭据）；`local` 源完整可用。
- config 的声明式字段保留解析。这里**如实区分**（对照 opencode v2.3.0 源码核查，避免
  用「需外部服务/架构不同」一句话把能本地做的也搪塞过去）：
  - 已真实接线（逐项说清是 config 字段驱动、还是能力由别的机制落地）：
    `tool_output.max_bytes` 字段驱动截断阈值、完整输出落盘并返回 `output_path`（阶段 M）；
    `compaction` 由 config 字段驱动（阶段 I）。阶段 S 第一批又接线 4 项（见第 6 节）：
    `username`/`timezone` 注入 `# Environment` 段、`tool_output.max_lines` 按行截断、
    `worktree.directory`（`~/` 展开）覆盖 worktree 工具目录、`config.snapshots` 开关字段
    装配进 `ToolContext`（**仅字段与 helper，尚无 snapshot_* 工具消费**，不虚称已生效）。
    `worktree` / `mcp` 的**能力**分别由 `worktree_create/list/remove` 工具（阶段 L）、
    `mcp.rs` stdio 客户端 + 独立 `mcp.json`（阶段 E）落地；`[mcp]` 的 `config.toml`
    字段本身**仍零消费**（阶段 S 待接）。`mcp.timeout+servers` 合并同属待接。
    `share` / `media` / `experimental` 配置字段已随对应功能删除。
  - **纯本地可做、尚未接线的**（诚实记为待补，不是「不能做」）：`watcher.ignore`（FS 监听）、
    `policies` 8 个 action 的本地判定、`mcp.timeout+servers` 合并（阶段 S 待接）。
    `snapshots` 需单独说清：底层 `crates/core/checkpoint.rs` **已有** git tree 内容寻址
    `snapshot()/restore()/verify()` 并在 M1 failover 真实接线（`gdk.rs` checkpoints）；
    阶段 S 第一批只装配了 `config.snapshots` 开关字段（无工具消费），仍缺 `files/diff`
    结构化接口、`snapshot_files` / `snapshot_diff` agent 工具与 `revert` 上层接线——
    不是「完全没有快照能力」，也不是「开关已生效」。这些与「日志即真相」架构不冲突，
    列入后续阶段，**不谎称已接线**。
  - 确实需要外部服务/凭据的：`plugins`（npm/Node 生态）、`warming`（真实 LLM keep-alive）、
    `websearch`（搜索后端）、远程 MCP HTTP/OAuth、references 的 git clone（需网络+凭据）。
    **instruction/skill 的 URL 源不在 C 类**：`config.rs` 已用 `fetch_text`（ureq 5s 超时）
    拉取并缓存到 `.jita/cache/skills/`，离线明确跳过——属已实现的本地拉取。
- `compaction.buffer` 语义差异（如实标注，已用 v2.3.0 webfetch 原文二次核对）：opencode
  是 `Percent("1%"–"99%")` **或** `NonNegativeInt` token 数，含义是「压缩前在窗口下方留出的
  余量」；触发阈值公式 `ceiling = window − round(window × pct / 100)`（token 单位，非字符/
  字节），`buildPrompt` 与 buffer 无关，`keep` 是嵌套 `{ tokens?: number }`。jita 阶段 I
  把它当「摘要字符预算 `max_summary_chars`」（`session.rs`），单位与含义都不一致。阶段 S
  拟新增独立 `buffer_percent` 字段换算、保留旧 `buffer` 字符预算语义以兼容脚本零回归
  （`agent_compaction.rs` 5 项端到端均未设置 `buffer`），不改 `provider.rs` 推理边界函数体。
- 自动压缩是 **opt-in**（`auto` 默认 false，可 `JITA_COMPACT_AUTO=1` 或 config 开启）：
  压缩只折叠「发给模型的 messages」，日志仍是唯一真相；未达到阈值或脚本模式不折叠。
  这是刻意的——脚本推理依赖完整 conversation 计数推进，折叠它会导致死循环。

## 6. 实现状态与证据（阶段 A–R + 阶段 S 第一批暂停检查点）

> 本节保留阶段 A–S 的历史证据。W5 删减后，证据里的 `artifact_*`/`automation_*`、
> `jita agent share`、media 生成工具、formatter 26 项与条件启用、Zed 风格 keymap 已不再
> 存在；保留项仍应按下方命令回归。对照表第 1 节已按当前状态标注。

分层与目录约定见第 2/3 节。可见证据：

| 功能 | 证据 |
| --- | --- |
| 内置 7 个 agent、自定义 frontmatter（v1/v2）、发现、覆盖/禁用、default_agent、@ 提及 | `cargo test -p jita-agent definition::tests`（agent 定义/发现/frontmatter 解析） |
| 权限规则（last-match 通配、默认 `.env` ask、~/$HOME 展开、ask/once/always/reject） | `cargo test -p jita-agent permission::tests` |
| opencode 工具 + 别名，全部真实可执行（fs/shell/web/meta/codemode；media 已删除） | `cargo test -p jita-agent tools::*`（各工具模块单测） |
| instructions / system prompt / @ 引用 / 命令 / skills / compaction / title / summary / todo / hooks / MCP stdio 客户端 | `cargo test -p jita-agent`（各库层模块单测） |
| GDK 接入（工具清单按 agent 权限过滤、call 权限闸门、system prompt 组装） | `cargo test -p jita-session`（GDK 接入单测） |
| hooks 运行时（tool.before/after、permission.ask 落盘）+ agent 级模型参数（model/variant/temperature/top_p/steps/headers/body） | `cargo test -p jita-session agent_runtime::tests` / `provider::tests`；`cargo test -p jita --test agent_runtime`（hooks 落盘 / 默认不新增记录 2 项） |
| CLI / 真实会话接入（list/show/tools/run、plan 拒绝写、build 脚本循环、agent run） | `cargo test -p jita --test agent_runtime`（CLI/真实会话接入测试） |
| GUI 状态（注册表/选择/@ 提及、@ 补全/PickMention、权限/todo/hooks 卡片时间线投影） | `cargo test -p jita --test agent_gui_state`（3 项）+ 真窗口截图 `docs/story-shots/17`–`21` |
| 权限批准闭环（持久规则 + reply + GUI 按钮 + 重跑放行）、task 真实子会话、title/summary/compact 调模型 | `cargo test -p jita-agent permission::tests`（含批准后重跑）、`cargo test -p jita --test agent_runtime`（含 `permission_ask_then_always_reply_allows_rerun`、`subtask_list_and_run_starts_a_real_child_session`、`title_summary_compact_use_real_model_and_fallback_explicitly`）、`cargo test -p jita --test permission_gui`（1 项） |
| config 层（内联 agents/commands、全局权限、额外 instructions/skills/references、formatter/LSP 配置） | `cargo test -p jita --test agent_config`（4 项端到端：`config` 命令、list/show/tools 接线、项目级合并、真实会话写后格式化）、`cargo test -p jita-agent config::tests` |
| 写后格式化（W5 后：4 个内置 + 配置覆盖） | `cargo test -p jita-agent formatter::tests`（真实 rustfmt、未匹配/命令缺失跳过）、`config::tests`（`FormatterSpec` 字段 serde default）、`tools::fs::tests::write_runs_configured_formatter_and_reports_outcome`；`cargo test -p jita --test agent_config`（真实会话写后格式化） |
| LSP 诊断（stdio Content-Length 帧、initialize→didOpen→publishDiagnostics、agent 工具） | `cargo test -p jita-agent lsp::tests`（5 项，含 mock LSP server 全流程 + `lsp-diagnostics` 经 Registry 调用） |
| 额外 instructions / 命名引用源展开 | `cargo test -p jita-agent prompt::tests` / `reference::tests`（config instructions 注入 system prompt、`@<name>/<path>` 展开） |
| 域化 hooks（8 域 15 事件、域过滤注册、运行时触发） | `cargo test -p jita-agent hooks::tests`、`cargo test -p jita-session agent_runtime::tests::runtime_hook_bus_covers_all_eight_domains`（1 项）；真窗口截图 `docs/story-shots/27` |
| 运行时自动压缩（provider 请求边界折叠、脚本零回归、config/环境变量驱动） | `cargo test -p jita-agent session::tests`（6 项）、`cargo test -p jita-session provider::tests::compact_request_messages_folds_only_when_enabled`、`cargo test -p jita --test agent_compaction`（端到端：脚本默认/脚本开启不折叠回归防护/provider 请求含 `<compaction>`/默认不压缩/config.toml 驱动） |
| instruction 发现语义（AGENTS.md 优先 / CLAUDE.md 回退 / 全局 `~/.claude/CLAUDE.md` 回退 / global 先 / claude 开关） | `cargo test -p jita-agent instruction::tests`（3 项：回退不重复、全局回退与顺序、claude 开关）、`cargo test -p jita --test instruction_cli`（2 项端到端：`jita agent config` 的 `discovered_instructions` 在真实命令里体现语义）；真窗口冒烟截图 `docs/story-shots/28` |
| external_directory 权限动作（越界路径询问/批准后放行、`~`/`$HOME` 展开、路径动作资源匹配） | `cargo test -p jita-agent permission::tests`（越界纯函数/默认 ask/路径动作展开）+ `tools::tests::safe_path_*`（2 项）、`cargo test -p jita --test external_directory`（2 项端到端：默认被拦写 permission 记录工具不执行 / `jita agent permission allow` 批准后外部文件真正写入）；真窗口截图 `docs/story-shots/29` |
| 工具族真实化 + 精确名 + Policy.direct + codemode 真实执行（阶段 L） | `cargo test -p jita-agent actions::tests`（5 项：worktree 真实 git add/list/remove、artifact CRUD、automation 生命周期、models/mcp/session_read、名称防穿越）+ `codemode::tests`（3 项：真实执行命名空间子工具、deny 不可借 codemode 绕过、禁嵌套）+ `tools::tests::namespaced_subtools_hidden_from_model_but_in_full_registry`（1 项）、`cargo test -p jita --test agent_actions`（1 项端到端：codemode 编排 `artifact_create` 真实写文件、链完整）；`jita agent tools` 输出 49 全量 / 32 主模型 / 17 命名空间；M0 小模型真实通过（非跳过）；真窗口截图 `docs/story-shots/30` |
| 纯本地 config 能力接线 + 命令模板细则（阶段 M） | `cargo test -p jita-agent command::tests`（`$N` 吞并、无占位符追加、`$10` 不误伤等）+ `config::tests::tool_output_max_bytes_drives_char_limit`（1 项）+ `tools::tests::output_is_truncated`（截断落盘 `output_path`）、`cargo test -p jita --test agent_share`（端到端：share 导出 HTML/JSON 链完整不上传云端 / `config.tool_output.max_bytes=40` 驱动截断并落盘 301 字节完整输出）；真窗口截图 `docs/story-shots/31` |
| 验收可靠性（阶段 M） | `verify-milestones.sh` 的 M0 门槛加 `--test-threads=1`：两个真实模型（Ollama）测试并发会抢同一个本地模型、小模型偶发不产生 tool_call 导致偶发 FAILED；串行后连续复跑 `all` 稳定 `exit=0 / 267 ok / 0 FAILED` |
| formatter 全量对齐（阶段 N） | `cargo test -p jita-agent formatter::tests`（7 项）；`jita agent config` 显示 27 个 `formatter_specs`（26 内置 + 自定义 marker，含 ruff/pint/air/uv/biome）；真窗口写后格式化 `demo.fmt` 含 `FORMATTED:ENV_OK`（environment 注入生效）、RESULT 含 `formatted` metadata；截图 `docs/story-shots/32` |
| hooks 15 事件运行时全量触发（阶段 O） | `cargo test -p jita-agent hooks::tests`（6 项，含 `fire_standalone` 覆盖 4 个生命周期事件）、`cargo test -p jita --test agent_hooks`（4 项端到端：`SessionIdle` 出现在 `dev agent-run` 的 `hook_events` / title·summary·compact CLI fire 对应事件且 `hook_feedback` 非空 / `permission reply` fire `PermissionReplied` 属 permission 域 / 默认不写额外日志而 `JITA_AGENT_HOOKS=1` 时 `session.idle` 落盘 tui 可见）；真窗口截图 `docs/story-shots/33` |
| 权限细则对齐（阶段 P，B3；W2 修正无人值守语义） | `cargo test -p jita-agent permission::tests`（含多资源求值取最严、allows/assert_not_denied 不询问且 Blocked 带 rules/reason、Unattended 无人值守、ignoresCase）、`cargo test -p jita --test agent_permission`（`permission check` 的 effects/allows/blocked/unattended / GDK deny 日志带结构化 Blocked.rules+reason / 无人值守 ask 与外部副作用返回 `needs_human`，持久化 `always` 仍放行）；真窗口截图 `docs/story-shots/34` |
| W2 外部副作用租约闸门 + 权限不绕过 | `cargo test -p jita-core`（side_effect/coordinator）、`cargo test -p jita-agent tools::codemode::tests permission::tests`、`cargo test -p jita --test side_effect`（降级暂停、恢复后只执行一次）、`cargo test -p jita --test agent_permission`（无人值守 needs_human / always 放行）、`cargo test -p jita-session m3_external_push_paused_by_lease_then_resumes_once`、`cargo test -p jita --test permission_gui`、`cargo test -p jita --test coordinator_sim` |
| 命令系统细则（阶段 Q，B4/B9） | `cargo test -p jita-agent command::tests`（8 项，含双目录发现、config.shell+combineOutput、`$N` 吞并等）+ `config::tests::reference_sources_expand_home_and_respect_hidden`（1 项：`~`/`$HOME` 展开、hidden 不进补全、description catalog）、`cargo test -p jita --test agent_command`（2 项端到端：命令级 agent=plan 覆盖拦下 write / model 覆盖进 provider 请求且 build 对照放行 / `jita agent config` 的 `command_overrides`/`reference_catalog` 可见）；真窗口截图 `docs/story-shots/35`（GUI 输入 `/deploy` 后状态栏 Build→Plan） |
| 验收可靠性（阶段 Q） | `RemoteState::execute` 单次 `write_all` 原子写 + `entries()` 跳过被 SIGKILL 打断的残缺帧（文档 02 容错）；`jita-core side_effect::tests::remote_log_skips_torn_frames_from_killed_writers`（1 项）；修复 M3 failover 全量并行偶发 `EOF while parsing`，连跑 2 次 `cargo test --workspace` 稳定全绿（当时 239/0，阶段 R 后 243/0） |
| agent frontmatter v2 解析细则（阶段 R，B5） | `cargo test -p jita-agent definition::tests`（8 项，含 `frontmatter_sanitize_retries_unquoted_colon_and_tag` / `parse_rules_expands_home_only_for_path_actions`）、`cargo test -p jita --test agent_frontmatter`（2 项端到端：`jita agent show` 恢复含冒号/tag 的 description、`~` 规则资源展开而 bash 不改写）；真窗口截图 `docs/story-shots/36` |
| 阶段 S 第一批（config 声明式字段接线，暂停检查点） | `cargo test -p jita-agent`（`config` / `prompt` / `tools` 各新增 1 项，共 3 项）；`cargo test --workspace` 全绿（数字见末行）；`verify-milestones.sh all` exit=0（291 ok / 0 FAILED）；M0 小模型真实通过；wasm release 1.7M；无头构建 0 个 iced/wgpu；GUI 二进制通过。本批无 GUI 变更，不虚标真窗口截图 |
| W5 删减后回归 | `cargo build -p jita` / `cargo build -p jita --no-default-features` 通过；`cargo test -p jita-agent` **96 passed / 0 failed**；`cargo test -p jita --test agent_actions --test agent_config --test agent_command --test config_gui --test instruction_cli --test agent_runtime` 全绿；`cargo clippy -p jita-agent` 无 dead_code 警告 |
| 全量回归（M0–M5 原有门槛 + 新 agent 门槛 + 阶段 S 第一批） | `cargo test --workspace` **246 passed / 0 failed**（`verify-milestones.sh all` exit=0，291 ok；W5 前的历史数字） |

### 阶段 S 第一批（暂停检查点，非完整阶段）

> 用户要求暂停去配置 Cloudflare，本批只做「不依赖 opencode 语义二次核对、零回归风险最低」
> 的 4 项 config 声明式字段接线，收成一个检查点提交；**不是完整阶段 S**，不虚称已完工。
> 工作副本保持干净、仓库全绿，等用户回来再评估剩余项。

**已接线 4 项**（全部 serde default + 新字段默认关闭，不碰 gdk 权限闸门 / provider 推理边界 /
session_log append 三处红线）：

| 功能 | 代码落点 | 可见证据 |
| --- | --- | --- |
| `username` / `timezone` 注入 `# Environment` | `prompt.rs::environment_with` / `system_prompt_with_env`，`agent_runtime.rs` 传 config 值；旧 `environment()` / `system_prompt_with_extra()` 委托、零回归 | `cargo test -p jita-agent prompt::tests::environment_with_injects_username_timezone_and_keeps_legacy_clean` |
| `tool_output.max_lines` 按行截断 | `config.rs::tool_output_max_lines` → `ToolContext.output_line_limit` → `Registry::execute` | `cargo test -p jita-agent tools::tests::output_line_limit_truncates_by_lines_and_default_is_unchanged` |
| `worktree.directory`（`~/` 展开） | `config.rs::worktree_directory` → `actions.rs::worktrees_dir` | `config::tests::stage_s_declared_fields_parse_and_default_to_disabled` |
| `config.snapshots` 开关字段 | `config.rs::snapshots_enabled` → `ToolContext.snapshots_enabled`（默认 true） | 同上 `config::tests` |

**诚实边界（不虚标）**：
- `tool_output.max_lines` 实现是「先按行裁、再按字符裁」**两遍近似**；v2.3.0
  `core/tool-output.ts::truncate` 是「一次取 `min(行边界, 字节边界)`」，默认 2000 行 / 50 KiB。
  本批未按一次取 min 对齐，代码注释已如实标注，留到阶段 S 完整收尾。
- `config.snapshots` 只装配了字段与 helper，**尚无 `snapshot_*` 工具消费**，不等于开关已生效。
- `jita agent config` 的可见输出尚未扩展本批 4 项；本批无 GUI 变更，真窗口冒烟与 CLI 可见
  输出随完整阶段 S 补齐（不虚标已有截图）。

**只读子代理的 v2.3.0 精确语义核对结论**（webfetch 原文，留档供阶段 S 后续实施，本批不改代码）：
- `compaction.buffer` = `Percent("1%"–"99%")` **或** `NonNegativeInt` token 数；触发阈值
  `ceiling = window − round(window × pct / 100)`（token 单位，非字符/字节），`buildPrompt` 与
  buffer 无关，`keep` 是嵌套 `{ tokens?: number }`。jita 阶段 I 当字符预算，单位与含义都不一致；
  后续拟新增独立 `buffer_percent` 字段、保留旧 `buffer` 语义以兼容 `agent_compaction.rs` 5 项零回归。
- `policies` 8 action（`provider.use`/`tool.use`/`integration.connect`/`integration.use`/
  `mcp.use`/`skill.use`/`plugin.use`/`websearch.use`）：**默认 allow**（无匹配即放行）、`findLast`
  last-match、legacy `integration.use` 用 `:` 剥前缀而账号用 `#`、Linux 大小写敏感；
  `tool.use` 的 resource 是 `${event.action}:${resource}` 拼接串。
- `normalizeImages` 省略提示精确为 `[N image(s) omitted: could not be decoded.]` /
  `[... could not be resized below the image size limit.]`，按 reason 分组聚合成单条 text；
  `max_base64_bytes` 是 **base64 文本字节数**，`ResizerUnavailableError` 不省略图片。
- `snapshot.files(from,to)` 返回 **`RelativePath[]` 字串数组**（不是 `{path,oid,size}` 对象）；
  `diff` 对象键是 `file`/`patch`/`additions`/`deletions`/`status`（3 值）；`capture()` 返回单个 ID
  或 `undefined`；`restore` 入参是 `Map<path, snapshotID>`。按对象结构接线会整体错位。

**阶段 S 剩余待评估项**（纯本地、不依赖外部凭据）：`policies` 本地判定 + `jita agent policy check`、
snapshot `files/diff` + `snapshot_files`/`snapshot_diff` 工具 + `revert`、
`compaction.buffer` 百分比语义、`tool_output` 一次取 min 对齐、`mcp.timeout+servers` 合并、
`jita agent config` 可见输出扩展、真窗口冒烟。MCP stdio 运行时「不 spawn
进程」的缺口属独立子项（需给阻塞 `read_line` 加超时 + 进程池），不混入 config 接线主提交。

### 有意保留的差异（相对 opencode 2.3.0）

- `webfetch` / `websearch`：无外部服务时**明确报错**而不是静默成功；单机离线仍可用脚本模式（这是 jita 的设计目标）。媒体生成工具已删除。
- `codemode`：opencode 执行模型写的 TypeScript；Rust 版不引入 JS 运行时，改为让模型提交
  调用计划、由本工具（阶段 L 起）**逐个真实执行**并返回结果（此前「上层会按计划执行」只是
  注释、代码从未执行，阶段 L 已消除该虚标）；不执行任意代码，只执行注册工具。
- `task` / `subagent`：登记子任务并校验 agent 类型；真实子会话循环由 `jita-session` 的 `run_gdk` 复用（同一套会话日志与重做规则）。
- `title` / `summary` / `compaction`：提供 opencode 的提示词 + 确定性 fallback；`--model` 时用配置的 OpenAI 兼容端点调模型（未配置/失败显式降级）；结果由 CLI 返回，不写回 `*.hlog`（会话日志仍只存原始消息）。
- `artifact` / `automation`：阶段 L 曾补齐登记工具与精确名子工具的真实 CRUD / enabled 状态机；
  W5 判定它们既不让无人值守长任务更稳更快，也不让它更能被 agent 驱动，且维护成本明显，
  **已删除**。`mcp-events` 保留，资源列举仍由 `list_mcp_events` 等实现。
- 权限细则（阶段 P 已补齐 `allows`/`assertNotDenied`/`Blocked`/`Unattended`/`ignoresCase`/多资源求值）；
  以下几项 opencode 有、jita 因「会话真相在 `*.hlog` + goose 推理循环」架构不同而有意保留，
  如实标注不谎称接线：`permission.evaluate` **plugin hook 改写 effect**（jita 的 hooks 是
  反馈注入，不改写规则求值结果）、`CorrectedError`/`DeclinedError` 的「带反馈拒绝让模型继续 /
  结束 step」精细分流（jita 拒绝统一写 `permission_denied` 日志 + tool error）、saved 规则按
  `projectID` 作用域（jita 单机离线、用全局 `permission.json`）、`always`/`reject` 对**同批并行
  pending 请求**的批量放行/拒绝（jita 权限闸门一次一个工具调用、回复在独立 CLI 进程）。
- MCP：`mcp.json` 配置 + stdio JSON-RPC 客户端（`initialize` / `tools/list` / `tools/call`，含真实 mock server 端到端测试）。运行时工具链目前**只用 `load_config` 读 `mcp.json` 静态声明的 tools/resources，不 spawn 进程、不发 JSON-RPC**——`McpClient` 的完整进程能力在库层与测试坐实，运行时尚未接真实 server（阶段 S 待接，如实标注）；未接 HTTP/远程 MCP transport（需要真实服务端）。
- JS/Bun CodeMode 运行时属**架构有意保留**（不是凭据/硬件）：jita 全 Rust，`codemode` 用「调用计划逐个真实执行注册工具」替代执行模型写的 TypeScript。
- `opencode.config.*` 的 20 个分类是 `core/config/plugin/*.ts` 的 **plugin id**，不是 config.toml 字段（此前 explore 误分类，如实更正）；`policies` 8 个 action 的本地判定是纯本地逻辑，已在第 5 节列为阶段 S 待接。
- 会话真相仍在 `*.hlog`；所有 agent 输出都走文档 02 的意图/完成记录。

### 真窗口验收（已完成）

- **阶段 D/E**：GUI「`Ctrl+Shift+A` agent 选择浮层」已用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成：打开浮层、切换主 agent 到 Plan、`@general` 提及路由到子 agent（状态带芯片 General、任务下发运行中）；`Ctrl+N` 新建会话一并验证。截图 `docs/story-shots/12`–`16`。
- **阶段 F**：Tab 切换主 agent（Build↔Plan）、`@gen` 补全浮层（列出 `@general`，hidden 不进补全）、Tab 选中把 draft 换成 `@general `、`JITA_AGENT_HOOKS=1` 下时间线逐工具渲染 hooks 反馈行。截图 `docs/story-shots/17`–`21`。
- **阶段 G**：自定义 `gatekeeper` agent（`write: ask`）下，时间线渲染 6 张「权限 · 待批准」卡片，
  点「总是允许」出现 notice 且 `permission.json` 落盘；同 HOME 新会话的日志从
  `permission` 变成 `INTENT`/`RESULT`（`tool_calls=1`）——批准闭环可见。截图 `docs/story-shots/22`–`23`。
- **阶段 H**：`config.toml` 驱动的内联 agent 出现在「选择 agent」浮层、内联命令 `/ship` 在
  composer 渲染模板后下发、写后格式化在真实会话生效。截图 `docs/story-shots/24`–`26`。
- **阶段 I**：`JITA_AGENT_HOOKS=1`（域化 hooks 全开）跑脚本会话，时间线逐工具渲染
  `hooks · [hook] tool.before / tool.after` 反馈行 + 「任务已结束」，确认改了
  `call`/`apply_effects`/`run_gdk` 核心路径后不死循环、会话正常收尾。截图 `docs/story-shots/27`。
- **阶段 J**：instruction 语义改动后 GUI 冒烟——窗口正常启动、状态带 `Build ⌘⇧A`、
  空状态「让 agent 做点什么」正常渲染，确认后端 instruction 变更不影响 GUI。
  截图 `docs/story-shots/28`（instruction 回退的命令级证据见 `instruction_cli` 测试）。
- **阶段 K**：构造含 `external_directory` 权限记录的会话，GUI 时间线渲染
  「权限 · 待批准 external_directory · /tmp/jita-k-gui/outside」卡片 + 「总是允许」
  按钮，证明越界路径权限动作在真实桌面可见；截图 `docs/story-shots/29`。
- **阶段 L**：构造 provider mock 让模型返回 `codemode` 调用（计划编排
  `artifact_create` + `automation_create`），GUI 时间线渲染
  `· codemode {"intent":"阶段 L: 经 codemode 编排命名空间子工具","calls":[{"tool":"artifact_create"… → 完成`
  工具行，且 `.jita/artifacts/report.txt` 与 `.jita/automations/nightly.json` 真实落盘——
  证明命名空间子工具经 codemode 编排在真实桌面可见、副作用真实生效；截图
  `docs/story-shots/30`。
- **阶段 M**：`config.toml` 设 `tool_output.max_bytes=60`，provider mock 让模型调用
  `shell` 打印 300 字符，GUI 时间线渲染 `· shell {"command":"echo BBBB…" → 完成` 工具行；
  完整输出（301 字节）落盘到 `sessions/tool-output/tool_*.txt`、完成记录含 `output_path`，
  同会话已导出 `s1.share.html`（5 条记录、chain_valid）——证明阶段 M 改动后 GUI 会话
  时间线正常、不死循环，截断落盘与本地导出在真实桌面可见；截图 `docs/story-shots/31`。
- **阶段 N**：`config.toml` 定义自定义 formatter（`.fmt` + `environment
  JITA_FMT_MARKER=ENV_OK`），provider mock 让模型写 `demo.fmt`，GUI 时间线渲染
  `· write_file demo.fmt → 13 bytes` 工具行、会话正常收尾；`demo.fmt` 实际含
  `FORMATTED:ENV_OK`（写后格式化 + environment 注入真实生效）、RESULT 含 `formatted`
  metadata、`jita agent config` 显示 27 个 formatter_specs（26 内置对齐 + 自定义）——
  证明 formatter 全量对齐在真实桌面可见；截图 `docs/story-shots/32`。
- **阶段 O**：`JITA_AGENT_HOOKS=1` 跑 3 步脚本会话，GUI 时间线渲染 3 组
  `write_file` 工具行 + `hooks · [hook] tool.before / tool.after` 反馈行，末行
  **`hooks · 会话 s1 进入空闲`**——证明此前只在枚举的 `SessionIdle` 生命周期事件
  在真实运行时 fire、落盘并在真实桌面可见；命令级证据（`dev agent-run` 的
  `hook_events` 含 SessionIdle、CLI 的 `hook_events`/`hook_feedback`）见 `agent_hooks`
  端到端测试；截图 `docs/story-shots/33`。
- **阶段 P**：`config.toml` 设全局 `write` deny、provider mock 让模型写 `blocked.txt`，
  GUI 时间线渲染「**权限 · 已拒绝 write · blocked.txt**」琥珀卡片，会话日志
  `permission_denied` 带结构化 `rules`（含 deny 规则）与 `reason:"Permission denied: write"`、
  `tool_calls=0`——证明结构化拒绝（`Blocked`）在真实桌面可见、工具确实被拦下；
  `jita agent permission check` 的命令级证据见 `agent_permission` 端到端测试；
  截图 `docs/story-shots/34`。
- **阶段 Q**：`$HOME/.config/jita/commands/deploy.md` 定义命令（`agent: plan`、
  `` !`echo ...; echo ... 1>&2` ``），GUI composer 输入 `/deploy prod` 回车，状态栏从
  **Build ⌘⇧A** 切换为 **Plan ⌘⇧A**、notice「任务已结束」——证明 `{command,commands}`
  目录发现、命令级 `agent` 覆盖（switchAgent）在真实桌面可见、命令成功下发；命令渲染的
  `config.shell`/combineOutput 与 model 覆盖由库层单测 + `agent_command` 端到端验证
  （脚本模式不把 prompt 写进 `*.hlog`，属既有行为）；截图 `docs/story-shots/35`。
- **阶段 R**：自定义 agent `reviewer.md`（`description: Fix: the login bug` 含
  未加引号冒号）经 GUI「选择 agent」浮层显示第 3 个可选 agent `reviewer`、完整
  description `Fix: the login bug` 可见（此前会被 YAML 解析失败整段丢弃），证明
  frontmatter sanitize 容错在真实桌面可见；`jita agent show` 另核对 description/
  steps/mode，`expandPermissions` 的 `~/` 展开由 `agent_frontmatter` 端到端核对；
  截图 `docs/story-shots/36`。
- 步骤与断言见 `docs/desktop-story-report.md`。
