# 15 · agent 功能对照与实现

> 目标：opencode（anomalyco/opencode v2.3.0）有的 agent 功能，jita 都要有。
> 本文是功能对照与实现索引；正确性核心仍遵守 [02](02-session-and-failover.md)。
> 研究方式：浅克隆 `https://github.com/anomalyco/opencode` 到 `/tmp/opencode-ref`，
> 读 `packages/core/src/{agent,permission,tool,session,command,skill,reference}*` 与
> `packages/schema/src/{agent,config/agent,permission,config/command}*`。

## 1. 功能对照

| 类别 | opencode | jita 实现 |
| --- | --- | --- |
| 内置 agent | `build`（默认 primary）、`plan`（只读 primary）、`general`、`explore`（subagent）、`title`/`summary`/`compaction`（hidden） | `jita_agent::definition::builtins()` |
| 自定义 agent | `{agent,agents,mode,modes}/**/*.md` + frontmatter：`description`、`mode`(subagent/primary/all)、`model`/`variant`、`temperature`、`top_p`、`prompt`/`system`、`tools`、`permission`、`steps`/`maxSteps`、`hidden`、`color`、`disable`/`disabled`、`options`；配置 `default_agent` | `definition::load_markdown` / `discover`（`~/.config/jita/agent/`、项目 `.jita/agent/`、`agent|agents|mode|modes`） |
| agent 选择 | Tab 切换、`@general` 提及、hidden 不进补全 | `jita agent list|show|run`、GUI Tab / `@`、composer |
| 权限 | `Rule{action,resource,effect: allow\|deny\|ask}`、last-match 通配、默认 `* allow` + `read *.env ask`；请求回复 `once/always/reject`；`external_directory`/`read`/`edit` 路径动作、`~`/`$HOME` 展开 | `jita_agent::permission` |
| 工具（核心） | `shell`、`read`、`write`、`edit`、`patch`、`glob`、`grep`、`webfetch`、`websearch`、`file-diff` | `tools::fs` / `tools::web` / `tools::shell` |
| 工具（会话/规划） | `todo`(todowrite/todoread)、`question`、`task`/`subagent`、`skill`、`session-search`、`artifact`、`automation` | `tools::meta` |
| 工具（其它） | `image-generate`、`video-generate`、`mcp-resource`、`mcp-events`、`opencode`、`codemode` | `tools::media` / `tools::meta` / `tools::codemode` |
| 系统提示 | 环境信息 + instructions（`AGENTS.md`/`CLAUDE.md`/`instruction` 配置） + agent system | `prompt::system_prompt` / `instruction` |
| 上下文 | compaction（压缩）、title（3–5 词标题）、summary（PR 式摘要） | `session::compaction` / `title` / `summary` |
| 命令 | `/command` markdown：`description`、`agent`、`model`、`template`、`subagent`/`subtask`；模板 `$ARGUMENTS`、`!`shell`、@file | `command` |
| skills | `SKILL.md`（`name`、`description`）、`skill://` URI、`skill` 权限 | `skill` |
| 引用 | `@file`、`@dir`、`@agent`、`@skill` 展开 | `reference` |
| todo | 会话内待办列表（pending/in_progress/completed/cancelled） | `todo` |
| MCP | MCP servers → 工具与资源 | `mcp` |
| hooks | `tool.execute.before/after`、permission、compaction、title | `hooks` |
| 模型 | agent 级 `model`/`variant`/`temperature`/`top_p`、`request` headers/body | `definition` + `jita-session::provider` |
| 输出 | 截断、metadata、diff、格式化/LSP | `tools::ToolResult` |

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

## 5. 与 opencode 的差异（有意保留）

- 工具名 `write_file` 作为 `write` 的别名保留（jita 既有会话日志与验收依赖它）；
- 所有工具默认在**工作区内**执行，外部副作用仍走文档 02 的意图记录 + 权限系统；
- 单机断网可用：`webfetch`/`websearch`/`image-generate`/`video-generate` 在无网络时明确报错而不挂住；
- 会话真相仍在 `*.hlog`；compaction/title/summary 的输出也写进日志，替补后不用重算。
