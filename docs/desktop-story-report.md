# 桌面验收报告（iced 前端）

> 方式按用户决定：**不用界面单元测试**，在用户当前 KDE Plasma 桌面上跑真窗口，
> 由 agent 通过 opencode 里配置的 `kwin-mcp`（0.12.0，live session）亲自发键鼠、截图；
> 断言落在副作用上（会话目录、工作区文件、`jita status`、配置文件权限）。
> 截图存 `docs/story-shots/`（已纳入 git；`target/` 被 gitignore，早期 01–11 已迁入），给人看，不做像素对比。

## 环境

- 桌面：KWin Wayland（`wayland-1`），`kwin-mcp --default-live-session`（配置在 `~/.config/opencode/opencode.json`）
- 输入：KWin 私有 EIS 接口（键鼠注入），截图：`screenshot2` backend
- 隔离：`HOME=/tmp/jita-desktop-story/home`、`JITA_SESSIONS_DIR`、`JITA_PROVIDER_CONFIG` 全部指向临时目录，不碰用户真实数据
- 二进制：`cargo build -p jita`（iced `=0.14.0`）

## 走过的结果

| 步骤 | 操作（kwin-mcp 工具） | 可观察结果 | 截图 |
| --- | --- | --- | --- |
| S1 首次启动 | `launch_app` → `focus_window` → `screenshot` | 中文正常、空状态「让 agent 做点什么」、状态带 `本机 · epoch 0 · 单机` 与「未配置模型 · 脚本模式」、**无演示数据** | `01-first-launch.png` |
| S2 新建会话 | `keyboard_key ctrl+n` → 点标题框 → `keyboard_type_unicode 桌面验收` → `Return` | 浮层带默认工作目录、中文上屏、回车创建、notice「已新建」 | `02-new-session.png` `03-cjk-title.png` |
| S7 重启 | `alt+F4` → `launch_app` → `focus_window` | 会话仍在轨道且被选中（扫描磁盘上的 `.workspace` 种子） | `04-restart-s7.png` |
| S2/S3 下达任务（脚本模式） | 点 composer → `keyboard_type_unicode 在 a.txt 里写 hello` → `Return` | `s1.hlog` 25 条、`chain_valid=true`、6 意图+6 完成、工作区 6 个文件、`jita status` 列出 `s1`（last_seq 25、epoch 1）；时间线依次出现用户气泡、工具行、「任务已结束」 | `05-script-run-timeline.png` |
| S6 凭据页 | `keyboard_key ctrl+shift+k` | 浮层完整：启用开关、生效来源、6 个字段、预设/保存/测试连接 | `06-settings-page.png` |
| S6 保存 | 点「本地 Ollama · qwen3.5」→ 点「保存」 | `provider.toml` 权限 **0600**、内容完整；状态带变为「模型已配置 · 本机文件」 | `07-ollama-preset.png` |
| S6 真实模型 | `Escape` → `ctrl+n` → 创建 → 点 composer → `keyboard_type Write the text hello into a.txt…` → `Return` | 新会话 `2-2`；**`a.txt` = `hello`**（qwen3.5:0.8b 的 tool_call 写出）；日志 10 条、`jita status` 列出两个会话；时间线显示用户消息、`write_file a.txt → 5 bytes`、agent 回复 | `08-real-model-done.png` |

## 过程中发现的缺口与修复

| # | 卡在哪 / 现象 | 原因 | 改了什么 |
| --- | --- | --- | --- |
| 1 | 时间线每行右侧出现 6 个灰色空方块 | goose 把每个工具结果也写成 `UserMessage(toolResponse)`，文本为空，UI 仍渲染了空的用户气泡 | `gui/node.rs`：空文本不再 push `TimelineRow::User` |
| 2 | 新建会话后轨道不显示该会话 | 「日志即真相」下还没有 `*.hlog` | `node/scan.rs`：把 UI 落盘的 `<session>.workspace` 种子也扫成空会话（仍是磁盘真相，不是内存状态） |
| 3 | 新建浮层里回车不创建 | 表单字段没绑 `on_submit` | `gui/view.rs`：`field()` 支持 `on_submit_maybe`，标题/工作目录回车即创建 |
| 4 | 工具行把整个 JSON 参数铺出来，很吵 | 直接 `payload.to_string()` | `gui/node.rs`：只取 `path` 与 `bytes`，时间线一行 `write_file a.txt → 5 bytes` |
| 5 | 时间线铺满窗口宽度 | 正文列没有最大宽度 | `gui/view.rs`：正文列 `max_width(760)` 并居中 |
| 6 | 中文可能变方块 | iced 默认字体不含 CJK | `gui/app.rs`：运行时经 `fc-match` 找 Noto Sans CJK SC，`.font()` 显式加载（不嵌进二进制） |
| 7 | `iced::time::every` 不可用 | 默认 `thread-pool` backend 没有 timer | workspace iced 依赖加 `features = ["tokio"]` |
| 8 | `application()` 的闭包 HRTB 报错 | `.theme`/`.subscription` 闭包生命周期不满足 `for<'a>` | 改为普通 `fn` 函数 |
| 9 | 预设后状态带文字重复（「模型已配置 · 未配置 · 脚本模式」） | `config_source` 只在保存后刷新 | 保存后同步刷新 `config_source`（截图里已是「本机文件」） |

## 验证命令

```bash
cargo test --workspace                    # 核心正确性门槛（kill -9 / 复制 / epoch）全绿
cargo build -p jita --no-default-features # 无头构建，cargo tree 无 iced/wgpu
./scripts/verify-milestones.sh all        # m0_…m5_ 前缀门槛
```

界面单元测试（`gui/ui.rs` 的 `run_ui` 布局测试、旧 `tests/window.rs`）已按用户决定删除；
**核心正确性门槛保留**——它们是 docs/02 的正确性核心，不是界面测试。

## 多机页真窗口验收（文档 13 阶段 6）

kwin-mcp live session，隔离 HOME/会话/配置：`Ctrl+Shift+M` 打开「多机 · coordinator」。

| 步骤 | 操作 | 结果 | 截图 |
| --- | --- | --- | --- |
| 单机态 | `keyboard_key ctrl+shift+m` | 「单机已完整可用，多机才需要 Cloudflare」、Token 掩码输入、部署按钮、加入已有池地址输入 | `09-multi-node-single.png` |
| 加入 | 起本地模拟 coordinator（:18787）→ 地址框输入 → 点「加入已有的池」 | `coordinator.toml` 0600 落盘；`jita cloud status` 返回 multi + healthy；顶栏芯片「coordinator 已连接」；页面切到地址/池/节点/仲裁者 + 名册 + 测试连接/断开 | `10-multi-node-connected.png` |
| 退回 | 点「断开（退回单机）」 | 配置文件删除；`cloud status` 回到 single；页面回单机态 | `11-multi-node-disconnect.png` |

> 注：阶段 7 把「断开」改成严格模式——先把 coordinator epoch 导回本地仲裁（取较大值），coordinator 不可达时**拒绝**断开以免 epoch 倒退，需要 `jita cloud disconnect --force` 才强制删配置。上面截图 11 记录的是阶段 6 当时的行为；严格模式由 `cloud_migration` 门槛覆盖。

## 未覆盖（后续）

- S4 外部操作批准 / 拒绝：脚本模式不产生外部步骤，UI 的琥珀卡片与 `A`/`R` 位置已留，需要含外部步骤的脚本。
- S8 节点 `kill -9` 恢复、S9 无 Cloudflare 离线、S10 daemon 与窗口共存、S11 多机：需要独立演练或第二台机器。
- 草稿（composer 未发送文字）跨重启保留未做。


## agent 阶段 D/E 的真窗口验收（已完成）

2026-11-21 桌面解锁（`loginctl unlock-session 3`，`LockedHint` yes→no）后，用 `kwin-mcp` live session 亲自发键鼠完成（隔离 `HOME=/tmp/jita-agent-accept-home`）。截图见 `docs/story-shots/12`–`16`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| A1 打开浮层 | `focus_window` → `keyboard_key ctrl+shift+a` | 「选择 agent」浮层列出 Build（● 默认）/ Plan，说明 `@general`/`@explore` 提及；状态带芯片 `Build ⌘⇧A`；「共 2 个可选 agent，5 个隐藏/子 agent」 | `12-agent-select.png` |
| A2 切换主 agent | `mouse_click`「切换到 Plan」 | 浮层关闭；状态带芯片变 `Plan ⌘⇧A`；notice「已切换到 agent「Plan」」 | `13-agent-switched-plan.png` |
| A3 新建会话 | `keyboard_key ctrl+n` → 点「创建并选中 ⏎」 | 浮层预填标题「任务 1」、工作目录 `/tmp/jita-agent-accept-home/jita/ws/1-1`；创建后左侧会话「1」被选中、notice「已新建「任务 1」」 | `14-agent-new-session.png` `15-agent-session-created.png` |
| A4 @ 提及路由 | 点 composer → `keyboard_type @general search` → `Return` | 状态带芯片变 `General ⌘⇧A`、notice「任务已下发 · 脚本模式」、左上角「运行中」、composer 清空；即 `@general` 解析为子 agent 并把 `JITA_AGENT=general` 注入会话 | `16-agent-mention-general.png` |

补充可见证据（已通过）：`cargo test -p jita --test agent_gui_state`（注册表/选择/提及的状态逻辑）、`cargo test -p jita --test agent_runtime`（CLI + 权限 + 会话日志接入）、`cargo test -p jita-agent`（48 项 agent 功能测试，含 MCP stdio mock server）、`cargo test --workspace` 147/0。


## agent 阶段 F 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-agent-f-home`，启动时带 `JITA_AGENT_HOOKS=1`）。截图见 `docs/story-shots/17`–`21`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| F1 Tab 切换主 agent | `keyboard_key Tab` | 状态带芯片 `Build ⌘⇧A` → `Plan ⌘⇧A`，notice「已切换到 agent「Plan」」；再按一次回到 `Build ⌘⇧A` | `17-tab-switch-to-plan.png` `20-tab-switch-back-to-build.png` |
| F2 @ 补全浮层 | 点 composer → `keyboard_type @gen` | composer 上方出现「@ 提及 · Tab 选中」条 + `@general` 候选按钮（hidden 主 agent 不在补全里） | `18-mention-completion.png` |
| F3 Tab 选中补全 | `keyboard_key Tab` | 补全条消失、draft 变成 `@general ` | `19-mention-picked-by-tab.png` |
| F4 hooks 运行时接线 | Build agent 下 `keyboard_type write files now` → `Return`（`JITA_AGENT_HOOKS=1`） | 时间线每个 `write_file gdk-step-N.txt → 11 bytes` 后紧跟一行 `hooks · [hook] tool.before write_file · [hook] tool.after write_file (36 chars)`，6 步全部可见；「任务已结束」 | `21-hooks-timeline.png` |

补充可见证据（已通过）：`cargo test -p jita --test agent_gui_state`（3 项：注册表/选择/提及、@ 补全与 PickMention、权限/todo/hooks 卡片的时间线投影）、`cargo test -p jita --test agent_runtime`（7 项，含 hooks 落盘与默认不新增记录）、`cargo test -p jita-session`（5 项，含 hooks 总线与 agent 级模型参数）、`cargo test --workspace` 153/0。权限卡片与 todo 看板由「手工构造会话日志 → `NodeHandle::timeline()`」的单测覆盖（脚本模式不产生这两类记录）。


## agent 阶段 G 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-g-gui-home`，启动时 `JITA_AGENT=gatekeeper`；自定义 agent 在 `.config/jita/agent/gatekeeper.md` 里把 `write` 设为 `ask`）。截图见 `docs/story-shots/22`–`23`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| G1 权限询问卡片 | `Ctrl+N` 建会话 → composer 输入 `write files now` → `Return` | 时间线渲染 6 张「权限 · 待批准 write · gdk-step-N.txt」琥珀卡片，每张带「总是允许」按钮；状态带芯片 `gatekeeper ⌘⇧A` | `22-permission-ask-cards.png` |
| G2 点「总是允许」 | `mouse_click` 第一张卡片的按钮 | notice「已保存「总是允许 write gdk-step-0.txt」· 重跑任务即放行」；`~/.config/jita/permission.json` 落盘一条 `{action: write, resource: gdk-step-0.txt, effect: allow}` | `23-permission-always-saved.png` |
| G3 批准闭环生效 | 同 HOME 新会话 `s2` 跑 `dev agent-run --steps 1` | 日志从 `permission` 记录变为 `INTENT`/`RESULT`（`tool_calls=1`），即规则被 `AgentRuntime` 加载后放行写工具 | 命令输出（非截图） |

补充可见证据（已通过）：`cargo test -p jita --test agent_runtime`（11 项，含完整「ask → always reply → 重跑放行」端到端、`subtask run` 真实子会话、`--model` 走 mock LLM 端点）、`cargo test -p jita --test permission_gui`（GUI 按钮落盘）、`cargo test --workspace`（阶段 G 提交时 159/0；阶段 H 后 178/0；阶段 I 后 191/0）。


## agent 阶段 H 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-h-gui-home`，`JITA_CONFIG_DIR=/tmp/jita-h-cfg` 指向含 `config.toml` 的目录：`default_agent = "writer"`、内联 `writer`/`reviewer` agents、内联命令 `ship`、命名引用源 `docs`、写后格式化 `marker`）。截图见 `docs/story-shots/24`–`26`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| H1 config 内联 agent | `focus_window` → `keyboard_key ctrl+shift+a` | 状态带芯片 `writer ⌘⇧A`（config 的 default_agent），浮层列出 Build / Plan / writer（Writes docs，● 选中），「共 3 个可选 agent，6 个隐藏/子 agent」（reviewer 为 subagent 不进切换列表） | `24-config-inline-agents.png` |
| H2 内联命令渲染 | `Ctrl+N` 建会话 → composer 输入 `/ship v1` → `Return` | 时间线用户气泡显示「Ship the release: v1」（config.commands.ship 模板 `$ARGUMENTS` 渲染），6 个 `write_file gdk-step-N.txt → 11 bytes` 工具行 | `25-config-inline-command.png` `26-config-ship-and-format.png` |
| H3 写后格式化生效 | （同一会话的脚本循环） | 工作区每个 `gdk-step-N.txt` 追加了 `FORMATTED` 行；ToolResult 里带 `formatted` outcome（`formatter=marker, ok=true`）；`hlog` 原始记录含渲染后的 `Ship the release: v1` | 命令输出 / `dev tui` / `dev replay`（`chain_valid=true`、`final_seq=25`） |

补充可见证据（已通过）：`cargo test -p jita --test agent_config`（4 项端到端：`config` 命令、list/show/tools 接线、项目级合并、真实会话写后格式化）、`cargo test -p jita --test config_gui`（GUI `State::new()` 应用内联 agents）、`cargo test -p jita-agent`（63 项，含 `config::tests` 3、`formatter::tests` 3、`lsp::tests` 5、`reference`/`prompt`/`fs` 各 1）、`cargo test --workspace` 178/0。


## agent 阶段 I 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-i-gui-home`，启动时 `JITA_AGENT_HOOKS=1` 打开域化 hooks 反馈落盘）。截图见 `docs/story-shots/27`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| I1 域化 hooks 会话回归 | `Ctrl+N` 建会话 → composer 输入 `write files now` → `Return` | 时间线渲染 6 个 `write_file gdk-step-N.txt → 11 bytes` 工具行，每个后紧跟 `hooks · [hook] tool.before write_file · [hook] tool.after write_file (65 chars)` 反馈行，末尾「任务已结束」；确认改了 `call`/`apply_effects`/`run_gdk` 核心路径后**不死循环**、会话正常收尾 | `27-domain-hooks-session.png` |

补充可见证据（已通过）：`cargo test -p jita-agent hooks::tests`（5 项，域过滤注册/8 域映射）、`cargo test -p jita-session`（8 项，含 `runtime_hook_bus_covers_all_eight_domains`、`compact_request_messages_folds_only_when_enabled`）、`cargo test -p jita --test agent_compaction`（5 项端到端，含「脚本模式即使开启压缩也绝不折叠」的死循环回归防护、provider 请求 `<compaction>` 折叠可见证据）、`cargo test --workspace`（阶段 I 提交时 191/0；阶段 K 后 202/0）、`verify-milestones.sh all` exit=0（阶段 I 243 ok；阶段 K 255 ok）。

> 备注：阶段 I 开发中曾在 `SessionLoader::load()` 折叠历史导致脚本推理的
> tool_request 计数永远变小而死循环；已把自动压缩移到 `ProviderInference::infer`
> 的请求边界（脚本模式完全不折叠）。上面的 I1 与 `scripted_mode_never_folds_even_when_compaction_enabled`
> 是该回归的防护证据。


## agent 阶段 J 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-j-gui-home`）。截图见 `docs/story-shots/28`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| J1 GUI 冒烟回归 | `launch_app` → `focus_window` → `screenshot` | 窗口正常启动、状态带 `Build ⌘⇧A`、空状态「让 agent 做点什么 / 还没有会话」、三个入口按钮正常渲染；确认阶段 J 的 instruction 发现语义改动（`instruction.rs` / `agent_cli.rs`）不影响 GUI | `28-instruction-gui-smoke.png` |

instruction 回退语义的命令级可见证据（真实 `jita agent config` 输出 `discovered_instructions`）：
- 同目录同时有 `AGENTS.md` 与 `CLAUDE.md` 时只列 `AGENTS.md`（`preferAgents`）；
- 删掉 `AGENTS.md` 后回退列出 `CLAUDE.md`，`JITA_INSTRUCTION_CLAUDE=0` 时不再列；
- 全局 `~/.claude/CLAUDE.md` 在 `~/.config/jita/AGENTS.md` 缺失时回退生效，且排在 project instruction 之前。

补充可见证据（已通过）：`cargo test -p jita-agent instruction::tests`（3 项）、`cargo test -p jita --test instruction_cli`（2 项端到端）、`cargo test --workspace`（阶段 J 提交时 195/0；阶段 K 后 202/0）、`verify-milestones.sh all` exit=0（阶段 J 249 ok；阶段 K 255 ok）。

## agent 阶段 K 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-k-gui/home`，会话目录 `/tmp/jita-k-gui/sessions` 由 provider mock 产生含 `external_directory` 权限记录的会话日志）。截图见 `docs/story-shots/29`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| K1 external_directory 权限卡片 | `launch_app`（带该 sessions 目录）→ `focus_window` → `screenshot` | GUI 时间线渲染「权限 · 待批准 external_directory · /tmp/jita-k-gui/outside」琥珀卡片 + 「总是允许」按钮；`dev tui` 显示 `{"permission":{"action":"external_directory","resources":["/tmp/jita-k-gui/outside"]}}`，证明此前虚标 + 安全缺口的权限动作真正接线并在真实桌面可见 | `29-external-directory-permission.png` |

补充可见证据（已通过）：`cargo test -p jita-agent permission::tests`（3 项：越界纯函数 / 默认 ask 规则 / 路径动作 `~` 展开）、`cargo test -p jita-agent tools::tests::safe_path_*`（2 项：默认拒绝越界 / `allow_external` 放行）、`cargo test -p jita --test external_directory`（2 项端到端：默认被拦写 permission 记录且工具不执行 / `jita agent permission allow` 批准后外部文件真正写入、chain_valid、意图/完成记录齐全）、`cargo test --workspace` 202/0、`verify-milestones.sh all` exit=0（255 ok）。

> 安全说明：阶段 K 前 `safe_path` 对绝对路径（哪怕 `/etc/passwd`）只要不含 `..` 就放行，`read`/`edit` 会静默读写工作区外文件。阶段 K 后越界路径默认需 `external_directory` 权限批准（默认 `ask`），修复该缺口；M0–M5 脚本模式工具都在工作区内（相对路径），零回归。

## agent 阶段 L 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-L-gui/home`，会话目录 `/tmp/jita-L-gui/sessions` 由 provider mock 产生：模型返回 `codemode` 调用，计划编排 `artifact_create` + `automation_create` 两个命名空间子工具）。截图见 `docs/story-shots/30`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| L1 codemode 编排命名空间子工具 | `launch_app`（带该 sessions 目录）→ `focus_window` → `screenshot` | GUI 时间线渲染 `· codemode {…"calls":[{"tool":"artifact_create"… → 完成` 工具行；`dev tui` 的 RESULT 记录含 `results`（`artifact_create`/`automation_create` 各 `ok:true`、`executed:2`）；工作区 `.jita/artifacts/report.txt`（`from codemode`）与 `.jita/automations/nightly.json`（`enabled:true`）真实落盘，证明阶段 L 的真实动作工具族经 codemode 编排执行、副作用在真实桌面可见 | `30-codemode-namespaced-tools.png` |

补充可见证据（已通过）：`cargo test -p jita-agent actions::tests`（5 项：worktree 走真实 `git worktree add/list/remove`、artifact 全 CRUD、automation create/list/pause/resume/delete 的 enabled 状态持久化、models/mcp/session_read 可调用、名称防穿越）、`cargo test -p jita-agent codemode::tests`（3 项：真实执行命名空间子工具计划、deny 规则不可借 codemode 绕过、禁止嵌套 codemode）、`cargo test -p jita-agent tools::tests::namespaced_subtools_hidden_from_model_but_in_full_registry`（1 项：主模型清单不含命名空间子工具、全量清单含）、`cargo test -p jita --test agent_actions`（1 项端到端：codemode 编排 `artifact_create` 真实写文件、chain_valid、意图/完成记录齐全）、`jita agent tools` 输出 49 全量 / 32 主模型 / 17 命名空间分类、`cargo test --workspace` 211/0、`verify-milestones.sh all` exit=0（261 ok）。

> 回归说明：阶段 L 初把 18 个精确子工具直接注册进主模型工具清单，导致 M0 的 `qwen3.5:0.8b` 面对 49 个工具不再产生 tool_call（`m0_local_small_model_drives_a_real_tool_call` 失败）。按 opencode `core/tool.ts` 的 `Policy.direct` 修正：命名空间/codemode 子工具 `direct=false` 不进主模型清单，由 codemode catalog 编排；`AgentRuntime::descriptors()` 改用 `model_descriptors`（只 direct）。修复后 M0 **真实通过（非跳过）**，全量 211/0。顺带消除 `codemode` 的虚标：此前注释声称「上层会按计划逐个调用」、代码只返回契约从未执行，阶段 L 改为真实执行调用计划。

## agent 阶段 M 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-M-gui/home`，会话目录 `/tmp/jita-M-gui/sessions`：工作区 `config.toml` 设 `[tool_output] max_bytes = 60`，provider mock 让模型调用 `shell` 打印 300 个 `B`）。截图见 `docs/story-shots/31`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| M1 tool_output 截断落盘 + share 导出 | `launch_app`（带该 sessions 目录）→ `focus_window` → `screenshot` | GUI 时间线渲染 `· shell {"command":"echo BBBB…" → 完成` 工具行，确认阶段 M 改动（`Registry::execute`/`command.rs`/`config`/`agent_runtime`/CLI）后会话正常收尾、不死循环；完整输出 301 字节落盘到 `sessions/tool-output/tool_*.txt`、完成记录 RESULT 含 `output_path`；同会话 `jita agent share` 导出 `s1.share.html`（5 条记录、`chain_valid:true`、`note` 明确不上传云端），证明纯本地 config 能力在真实桌面可见 | `31-tool-output-share-session.png` |

补充可见证据（已通过）：`cargo test -p jita-agent command::tests`（6 项：`$1..$N` 最后一个占位符吞并剩余参数、无占位符自动追加 input、`$10` 不被 `$1` 前缀误伤、shell/`@file` 展开）、`config::tests::tool_output_max_bytes_drives_char_limit`（1 项：`max_bytes` → 输出字符上限）、`tools::tests::output_is_truncated`（截断落盘 `output_path`、完整输出可回读）、`cargo test -p jita --test agent_share`（2 项端到端：share 导出 HTML/JSON 链完整且明确不上传云端 / `config.tool_output.max_bytes=40` 驱动截断并落盘 301 字节完整输出）、`cargo test --workspace` 217/0、`verify-milestones.sh all` exit=0（267 ok）、M0 小模型真实通过（非跳过）。

> 说明：阶段 M 兑现 docs/15 第 5 节此前如实标注的「纯本地待补」两项——`tool_output`（截断落盘 + config 阈值）与 `share`（本地导出 HTML/JSON）。`share` 只做纯本地导出，云端上传需要外部服务/凭据，属 C 类差异、明确不接线；剩下的 `snapshots`/`media`/`watcher`/`experimental` 仍如实列为「纯本地可做、尚未接线」，不谎称已做。

## agent 阶段 N 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-N-gui/home`，会话目录 `/tmp/jita-N-gui/sessions`：工作区 `config.toml` 定义一个自定义 formatter `.fmt` + `environment JITA_FMT_MARKER=ENV_OK`，provider mock 让模型调用 `write_file` 写 `demo.fmt`）。截图见 `docs/story-shots/32`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| N1 formatter 全量对齐（26 内置 + 条件启用 + environment） | `launch_app`（带该 sessions 目录）→ `focus_window` → `screenshot` | GUI 时间线渲染 `· write_file demo.fmt → 13 bytes` 工具行、会话正常收尾；`demo.fmt` 实际含 `FORMATTED:ENV_OK`（写后格式化真实生效且 environment 注入到进程）、RESULT 含 `formatted` metadata；`jita agent config` 显示 27 个 `formatter_specs`（26 内置精确对齐 opencode `builtins.ts` + 自定义 marker，含 ruff/pint/air/uv/biome）——证明阶段 N 改动后 GUI 正常、不死循环，条件启用与 environment 在真实桌面可见 | `32-formatter-alignment.png` |

补充可见证据（已通过）：`cargo test -p jita-agent formatter::tests`（7 项：26 个内置数量、`FormatterEnable` 条件类型与 `BUN_BE_BUN`、`ConfigContains` 的 findUp 依赖探测、`ConfigFiles`/`Any` 组合、environment 传给格式化器进程、真实 rustfmt 就地格式化、disabled/缺命令跳过）、`config::tests`（`FormatterSpec` 新增 `enable`/`environment` 字段 serde default 零回归）、`cargo test --workspace` 221/0、`verify-milestones.sh all` exit=0（267 ok）、wasm release 1.7M、无头构建无 iced/wgpu、M0 小模型真实通过（非跳过）。

> 说明：阶段 N 把对照表声称的「内置 11 个 formatter」升级为**精确对齐 opencode `core/formatter/builtins.ts` 的 26 个**，并实现 opencode 的条件启用语义（`FormatterEnable`：findUp 配置文件 / `package.json` 依赖 / `--help` 探测 / `Any` 组合）与 per-entry `environment`（`BUN_BE_BUN=1`）。opencode 用 Effect + npm.which + findUp 实现，jita 用纯本地文件/命令探测近似（不引入 JS 运行时 / npm 生态），差异在 docs/15 第 5 节如实说明。

## agent 阶段 O 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-O-gui/home`，会话目录 `/tmp/jita-O-gui/sessions`：`JITA_AGENT_HOOKS=1` 跑 3 步脚本会话）。截图见 `docs/story-shots/33`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| O1 hooks 生命周期事件运行时触发 | `launch_app`（带该 sessions 目录）→ `focus_window` → `screenshot` | GUI 时间线渲染 3 组 `· write_file gdk-step-*.txt → 11 bytes` 工具行 + 3 行 `hooks · [hook] tool.before / tool.after` 反馈行，末行 **`hooks · 会话 s1 进入空闲`**——证明此前只在枚举/单测的 `SessionIdle` 事件在真实运行时 fire、落盘（ClientInstruction `session.idle`）并在真实桌面可见；`dev agent-run` 的 `hook_events` 20 条含 `SessionIdle` | `33-hooks-lifecycle-events.png` |

补充可见证据（已通过）：`cargo test -p jita-agent hooks::tests`（6 项，含 `fire_standalone_covers_lifecycle_events_with_feedback` 覆盖 4 个生命周期事件 + LifecycleHook 反馈）、`cargo test -p jita --test agent_hooks`（4 项端到端：`session_idle_fires_at_end_of_gdk_loop` / `title_summary_compact_cli_fire_lifecycle_hooks`（三个 CLI 动作 `hook_events` 含对应事件、`hook_domain=session`、`hook_feedback` 非空）/ `permission_reply_fires_permission_replied_hook`（`hook_domain=permission`、事件带 `external_directory`）/ `session_idle_feedback_is_logged_only_when_hooks_enabled`（默认不写额外日志、`JITA_AGENT_HOOKS=1` 时 `session.idle` 落盘 tui 可见））、`cargo test --workspace` 226/0、`verify-milestones.sh all` exit=0（273 ok）、M0 小模型真实通过（非跳过）、wasm release 1.7M、无头构建无 iced/wgpu。

> 虚标修复说明：对照表此前声称「8 域 15 事件 hooks 运行时触发」，但 `PermissionReplied`/`SessionIdle`/`TitleGenerated`/`SummaryGenerated` 只存在于 `HookEvent` 枚举与单测、运行时从不 fire。阶段 O 在真实动作发生时补齐接线（GDK 会话循环结束 + 对应 CLI 命令），让 15 个事件全部运行时触发且有可见证据；默认不写额外日志（M0–M5 的 final_seq 不变），`JITA_AGENT_HOOKS=1` 时反馈落盘供 GUI/tui 观察。live session 中途断开过，已用 `session_connect` 重连完成验收。

## agent 阶段 P 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-P-gui/home`，会话目录 `/tmp/jita-P-gui/sessions`：工作区 `config.toml` 设全局 `write` deny，provider mock 让模型写 `blocked.txt`）。截图见 `docs/story-shots/34`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| P1 结构化权限拒绝（Blocked.rules/reason） | `launch_app`（带该 sessions 目录）→ `focus_window` → `screenshot` | GUI 时间线渲染「**权限 · 已拒绝 write · blocked.txt**」琥珀卡片，`tool_calls=0`（工具确实被拦下）；会话日志 `permission_denied` 带结构化 `rules`（含 `{"action":"write","resource":"*","effect":"deny"}`）与 `reason:"Permission denied: write"`——证明阶段 P 的 `Blocked`（对齐 opencode `BlockedError`）在真实桌面可见、替补后能重放「为什么没执行」 | `34-permission-denied-structured.png` |

补充可见证据（已通过）：`cargo test -p jita-agent permission::tests`（13 项，含 5 项新增：`effects_for_evaluates_all_resources_not_just_first` 多资源求值取最严 / `allows_and_assert_not_denied_never_ask` 只判定不询问且 Blocked 带 rules+reason / `unattended_rules_settle_asks_without_a_user` 无人值守 / `evaluate_many_case_respects_ignore_case` darwin 大小写 / 原有 8 项零回归）、`cargo test -p jita --test agent_permission`（3 项端到端：`permission_check_reports_effects_allows_and_unattended` 命令输出 effects/allows/assert_not_denied/blocked/unattended / `gdk_deny_logs_structured_blocked_rules` GDK 拒绝日志带结构化 rules+reason / `unattended_settles_external_directory_ask` `JITA_PERMISSION_UNATTENDED=allow` 放行且外部文件真实写入、`=deny` 拒绝不留待批准、默认 ask 挂住）、`cargo test --workspace` 233/0、`verify-milestones.sh all` exit=0（279 ok）、M0 小模型真实通过（非跳过）、wasm release 1.7M、无头构建无 iced/wgpu。

> 说明：阶段 P 对照 v2.3.0 `core/permission.ts`（会话间参考仓库被清理，已用 webfetch 重新取回全文核对）补齐 B3 纯逻辑细则并接入运行时与 CLI。`permission.evaluate` plugin hook 改写 effect、saved 按 projectID、CorrectedError/DeclinedError 精细分流、同批 pending 批量放行等因 jita「`*.hlog` 会话真相 + goose 推理循环 + 单机离线」架构不同，在 docs/15 第 6 节如实列为有意保留的差异，不谎称接线。

## agent 阶段 Q 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-Q-gui/home`，会话目录 `/tmp/jita-Q-gui/sessions`：`$HOME/.config/jita/commands/deploy.md` 定义命令 `agent: plan`，`config.toml` 设 `shell = bash`）。截图见 `docs/story-shots/35`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| Q1 命令级 agent 覆盖（switchAgent） | `launch_app`（带该 sessions 目录）→ `focus_window` → 点击 composer → `keyboard_type "/deploy prod"` → `Return` | composer 输入 `/deploy prod` 后状态栏从 **Build ⌘⇧A** 切换为 **Plan ⌘⇧A**、notice「任务已结束」、此前「未知命令 /deploy」消失——证明 `{command,commands}` 目录发现 + 命令级 `agent: plan` 覆盖真实生效、命令成功下发（GUI `submit` 把 `cmd.agent` 覆盖 `agent_id`、`cmd.model` 注入 `JITA_PROVIDER_MODEL`） | `35-command-agent-override.png` |

补充可见证据（已通过）：`cargo test -p jita-agent command::tests`（8 项：双目录 `{command,commands}` 发现、`render_with_shell` 按 config.shell 选 shell + combineOutput stdout/stderr、`$1..$N` 末位吞并、`$10` 不误伤、无占位符追加 input）、`config::tests::reference_sources_expand_home_and_respect_hidden`（1 项：`~`/`$HOME` 展开、hidden 不进补全、description catalog）、`cargo test -p jita --test agent_command`（2 项端到端：`command_agent_and_model_overrides_take_effect` 命令级 agent=plan 拦下 write（build 对照放行）、model 覆盖进 provider 请求 `/ config_reports_command_overrides_and_reference_catalog` 命令覆盖声明与命名源 catalog 可见）、`cargo test --workspace` 239/0（连跑 2 次稳定）、`verify-milestones.sh all` exit=0（285 ok）、M0 小模型真实通过（非跳过）、wasm release 1.7M、无头构建无 iced/wgpu。

> 说明：阶段 Q 补齐 B4 命令系统细则（命令级 agent/model 覆盖、config.shell、combineOutput、双目录发现）与 B9 的 config.references `~` 展开/hidden/description。脚本模式不把 `JITA_PROVIDER_PROMPT` 写进 `*.hlog`（既有 GDK 行为），故命令渲染的 shell 输出由库层单测 + CLI 端到端验证，真窗口证据聚焦 agent 覆盖切换（Build→Plan）。命令 subagent 分支创建真实子会话、`!shell` 并发 2、`joinLegacyVariant`、gray-matter 容错等因 jita 架构不同属有意保留（详见 docs/15 第 6 节）。

> 验收可靠性补充：全量并行时 `m3_failover_never_duplicates_push_or_message`（24 个子进程随机 SIGKILL）偶发 `EOF while parsing an object`——根因是 `RemoteState::execute` 用 `writeln!`（`write_fmt` 多次 write）被 kill 时留下半行 JSON，而 `counts`/`already_done` 逐行 `from_str?` 遇残缺帧即报错。已改为单次 `write_all` 写完整行（O_APPEND 单次写原子）+ 解析时跳过损坏行（对齐 `SessionLog` 残缺帧容错），加 `remote_log_skips_torn_frames_from_killed_writers` 单测；修复后全量连跑 2 次 239/0 稳定。这是文档 02「无论 kill -9 落在哪一步都不重复 push」的真实健壮性修复，不只是测试问题。

## agent 阶段 R 的真窗口验收（已完成）

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作完成（隔离 `HOME=/tmp/jita-R-gui/home`，会话目录 `/tmp/jita-R-gui/sessions`：`$HOME/.config/jita/agent/reviewer.md` 自定义 agent，frontmatter `description: Fix: the login bug` 含未加引号冒号）。截图见 `docs/story-shots/36`：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| R1 frontmatter sanitize 容错 | `launch_app`（带该 sessions 目录）→ `focus_window` → `ctrl+shift+a` 打开 agent 浮层 → `screenshot` | 「选择 agent」浮层显示「共 3 个可选 agent」，第 3 个 `reviewer` 的 description 完整显示 **`Fix: the login bug`**——证明含未加引号冒号的 frontmatter 值经 sanitize（block scalar 重试）恢复、未被整段丢弃，在真实桌面可见；`jita agent show reviewer` 另见 description/steps/mode 完整 | `36-frontmatter-sanitize.png` |

补充可见证据（已通过）：`cargo test -p jita-agent definition::tests`（8 项，含 `frontmatter_sanitize_retries_unquoted_colon_and_tag` 未加引号冒号 + 前置 `[Beta]` tag 容错、`parse_rules_expands_home_only_for_path_actions` pathActions 规则 `~`/`$HOME` 展开而 bash 文本不改写）、`cargo test -p jita --test agent_frontmatter`（2 项端到端：`jita agent show` 恢复含冒号/tag 的 description、`~/` 规则资源展开而 bash 不改写）、`cargo test -p jita-agent command::tests`（8 项，确认 split_frontmatter 改动对合法 YAML 零回归）、`cargo test --workspace` 243/0、`verify-milestones.sh all` exit=0（291 ok）、M0 小模型真实通过（非跳过）、wasm release 1.7M、无头构建无 iced/wgpu。

> 说明：阶段 R 对照 v2.3.0 `config/markdown.ts`（gray-matter sanitize 回退）与 `config/plugin/agent.ts`（expandPermissions 只对 pathActions 展开 home）补齐 B5 两个纯本地解析细则。`joinLegacyVariant`（v1 model+variant 合成 `model#variant`）、`nativeKeys` v1/v2 自动判定、decode 失败告警跳过等因 jita 采用「v1/v2 混合兼容解析 + 未知字段归 options」的更宽松设计，属有意保留的语义差异（详见 docs/15 第 5/6 节），不谎称逐字对齐。

> 附：本阶段收尾用两个只读核对子代理并行复核 `docs/15` 对照表诚实性，据其发现修正以下确凿的过时/误导表述（均随阶段 R 提交）：对照表 `Policy{hidden,direct}` 与 v2.3.0 tag 不符（该 tag `schema/tool.ts` 无 hidden 字段，改为「direct 分流 + snapshot(permissions)」）；`MCP` 行补「stdio 客户端已实现并测试，运行时工具链仅消费 `mcp.json` 静态声明、不 spawn 进程」；第 5 节把 `worktree`/`share`/`mcp` 三个 config.toml 字段「已接线」改为「能力由工具/CLI/mcp.json 落地、字段本身零消费（阶段 S 待接）」；`snapshots` 改为「底层 Checkpointer 已实现 capture/restore、缺上层 files/diff/revert」；`instruction/skill URL 源`从「需外部服务」移除（已 fetch_text 拉取+缓存）；补注 `compaction.buffer` 语义错位（jita 字符预算 vs opencode 百分比，阶段 S 拟修）；澄清 `opencode.config.*` 是 plugin id 非 config 字段；第 6 节证据表历史快照数字统一为定性描述，唯一权威数字保留末行全量回归 243/0。

## 阶段 S 第一批：config 声明式字段接线（暂停检查点，无 GUI 变更）

> 用户要求暂停去配置 Cloudflare，本批收成检查点提交即停。本批为**纯配置接线、无任何 UI
> 变更**，故本阶段**不新增真窗口截图、不虚标已验收**；真窗口冒烟与 `jita agent config`
> 可见输出扩展随完整阶段 S 补齐。以下为可见的命令/测试证据（详见 `docs/15` 第 6 节）：

- `cargo test --workspace` **246 passed / 0 failed**（新增 3 项库层单测：config 声明式字段
  helper 解析 + serde default 零回归、environment username/timezone 注入 + 旧签名零回归、
  output_line_limit 按行截断 + 默认关闭零回归）。
- `./scripts/verify-milestones.sh all` exit=0（291 ok / 0 FAILED）、M0 小模型真实通过（非跳过）。
- wasm release 1.7M；`cargo build -p jita --no-default-features` 0 个 iced/wgpu；GUI 二进制通过。
- 诚实边界：`tool_output.max_lines` 是「先按行裁、再按字符裁」两遍近似，v2.3.0 是「一次取
  `min(行边界, 字节边界)`」；`config.snapshots` 仅装配字段、尚无 `snapshot_*` 工具消费。

## 阶段 S GUI：Cloudflare 配置页真窗口验收

2026-11-21 用 `kwin-mcp` live session 在真实 KDE 桌面亲自操作（隔离 `HOME=/tmp/jita-S-gui/home`，
会话目录 `/tmp/jita-S-gui/sessions`，假 bundle `/tmp/jita-S-gui/bundle/{shim.mjs,coordinator.wasm}`）：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| GUI 配置表单 | `Ctrl+Shift+M` 打开多机页 → 填 Token / Account ID / Worker 名 / 包目录 / API 地址 | 5 个配置项在同一页可编辑、可滚动到底；Token 默认遮蔽；Account ID `0123…`、Worker `jita-ui-check-1`、包目录 `/tmp/jita-S-gui/bundle`、API 地址均可见 | `37-cloud-gui-config.png` |
| 部署参数透传 + 错误原文 | 点「部署到我的 Cloudflare」 | 页面显示子进程原文 **`PUT /accounts/0123456789abcdef0123456789abcdef/workers/scripts/jita-ui-check-1`** + `io: Connection refused (os error 111)`——证明 account id / worker 名 / API 地址 / bundle 四个配置都透传到子进程；随后 Token 输入框自动清空（用完即清、不保存） | `38-cloud-gui-deploy-error.png` |
| 销毁二次确认 | 填 Token → 点「销毁 coordinator（删除 Worker）」 | 红色确认行「确认销毁？会删除 Cloudflare 上的 Worker，不可恢复」+「取消」/「确认销毁」；点取消回到原状态 | `39-cloud-gui-destroy-confirm.png` |

补充可见证据（已通过）：`cargo build -p jita --bin jita` 无 warning；`cargo test --workspace` **246 passed / 0 failed**；
`verify-milestones.sh all` exit=0（291 ok / 0 FAILED）；wasm release 1.7M；无头构建 0 个 iced/wgpu。

> 说明：本页为**纯配置/交互改动**，按项目约定界面不做单元测试，验收全部走真窗口。未实现项（部署进度条与取消、
> 延迟显示、已连接页「升级 worker」）已在 `docs/13` 第 8 节如实标注，不虚标。

## 设置页主区域化 + 快捷键平台化验收（2026-11-21）

用户反馈两点后调整：① 配置类内容不该放顶层浮层；② 界面不应默认显示 Mac 快捷键。改动与验收：

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| 设置为主区域页面 | `Ctrl+Shift+M` | 主区域直接成为设置页（无遮罩、非弹窗），左侧会话轨道仍在；页头有 `Cloudflare 控制台`、`创建 API Token`、`← 返回会话 Esc`；模型提供方与「多机 · Cloudflare」同页 | `40-settings-cloudflare.png` |
| 返回会话（按钮） | 点页头「← 返回会话 Esc」 | 主区域回到会话空状态，composer 恢复；`selected` 不变（有会话时回到原会话） | `41-settings-back.png` |
| 返回会话（Esc） | `Ctrl+Shift+M` → `Esc` | 同样回到会话页（键盘路径） | 同 `41` |
| 快捷键平台化 | 观察状态带与 composer | Linux 上显示 **`Ctrl+Shift+A` / `Ctrl+Shift+M` / `Ctrl+Shift+K` / `Ctrl+N`**，composer 提示 `Ctrl+.` 停止、`Ctrl+N` 新会话；不再出现 `⌘`；macOS 构建仍显示 `⌘`/`⇧` | `40` / `41` |

> 说明：绑定本身一直是 iced 的 `Modifiers::COMMAND`（Linux = Ctrl），只是标签硬编码了 Mac 符号；
> 现在统一走 `state.rs::key_label()` 按平台生成。点击左侧会话轨道返回也已在 `SelectSession` 里接线
> （当前隔离会话目录为空，轨道无会话可点，未单独截图）。

## 快捷键管理验收（2026-11-21）

用户反馈「既然做了快捷键，那就做好快捷键管理」后补齐：单一来源 `gui/keys.rs`、平台标签、
`shortcuts.toml` 覆盖、冲突/解析错误提示、设置页可视化列表。

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| 配置覆盖生效 | 隔离 `shortcuts.toml` 写 `multi_node = "ctrl+alt+m"` → 重启 → 按 `Ctrl+Alt+M` | 设置页被打开（原默认 `Ctrl+Shift+M` 不再触发）；状态带显示 **`多机 Ctrl+Alt+M`** | `42-shortcuts-manager.png` |
| 设置页可视化 | 滚到「快捷键」分区 | 显示配置文件路径、页面/会话/布局/输入/通用分组、全部键位；`multi_node` 行标 **「已覆盖」**；Linux 标签全部为 `Ctrl+*`，无 `⌘` | `42` |
| 库层测试 | `cargo test -p jita --features gui --lib keys::` | 4 项：平台标签、修饰键/大小写匹配、覆盖 + 冲突检测、坏配置保留默认并报错 | 命令输出 |

> 说明：本轮之后 `state.rs` 的所有按键判断都改为 `state.keys.matches(id, ...)`，
> 界面文案改为 `state.keys.label(id)`；`char_is` 与硬编码 `cmd && shift && ...` 已删除。

## Zed 风格 keymap 验收（2026-11-21）

用户要求「像 Zed 一样」后重做快捷键管理：JSON keymap、context、chord、平台块、`null` 禁用、
后定义/更具体优先、前缀等待 1 秒、冲突提示、设置页可视化。

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| chord | 隔离 `keymap.json` 写 `"ctrl-k ctrl-m": "settings.multi_node"` → 重启 → 按 `Ctrl+K` | 状态带显示 **`Ctrl+K …`**（pending）；顶栏「多机」自动显示 `Ctrl+K Ctrl+M` | `45-chord-pending.png` |
| chord 完成 | 紧接着按 `Ctrl+M` | 设置页被打开（1 秒内两段） | 同 `44` |
| `null` 禁用 | 同一 keymap 写 `"secondary-shift-m": null` → 按 `Ctrl+Shift+M` | 不打开设置页（默认绑定被禁用）；设置页「已禁用（null）」列出 `Ctrl+Shift+M · Global` | `44-keymap-zed.png` |
| context 覆盖 | `{"context":"Settings","bindings":{"ctrl-alt-w":"settings.close"}}` | 设置页「关闭浮层/返回会话」显示 `Ctrl+Alt+W [Settings] 用户 / Esc [Global] 默认`——同一动作多 chord 都列出 | `44` |
| 设置页可视化 | 滚到「快捷键」分区 | 每个动作显示 chord、context、来源（默认/用户）、`已禁用` 标记；路径与「打开 keymap.json」按钮可见 | `44` |

> 诚实边界：context 仅 `Global`/`Sessions`/`Settings`/`Overlay` 与 `!`/`&&`/`||`/括号；
> 不支持 Zed 的 context 树（`>`）、属性（`os == ...`）、`fn-`、`use_key_equivalents`、
> `SendKeystrokes`、动作参数、可配置 chord 超时。已在 `docs/14` 如实标注。

## 设置弹窗 / 内联新建 / 托盘验收（2026-11-21）

| 场景 | 操作 | 断言（落在副作用上） | 截图 |
| --- | --- | --- | --- |
| 设置弹窗（Codex 风格） | `--open-settings`（等价 `Ctrl+Shift+K`） | 两栏：左侧「设置」+ 搜索 + 分类（模型提供方/多机/快捷键/关于），右侧大标题 + 放大后的表单；右上角 `×`；点击 `×` 关闭回到会话页 | `46-settings-dialog.png` |
| 内联新建 | `Ctrl+N` | 主区域**顶部内联表单**（标题/工作目录/创建），无遮罩、空状态与时间线仍可见；卡片撑满内容宽度 | `48-new-session-inline.png` |
| 托盘 | 点窗口关闭红点 → `gdbus ... Activate` | 进程 `jita` 仍在、窗口隐藏；Activate 后窗口恢复，设置弹窗状态保留（不是重启） | `47-tray-restore.png` |

补充：托盘已注册为 `org.kde.StatusNotifierItem-<pid>-1`（D-Bus 可见）；`exit_on_close_request(false)`
+ `window::set_mode(Hidden)` 实现关闭隐藏；`iced::exit()` 只在托盘菜单「退出」时调用。

