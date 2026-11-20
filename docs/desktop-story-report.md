# 桌面验收报告（iced 前端）

> 方式按用户决定：**不用界面单元测试**，在用户当前 KDE Plasma 桌面上跑真窗口，
> 由 agent 通过 opencode 里配置的 `kwin-mcp`（0.12.0，live session）亲自发键鼠、截图；
> 断言落在副作用上（会话目录、工作区文件、`jita status`、配置文件权限）。
> 截图存 `target/story-shots/`，给人看，不做像素对比。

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


## agent 阶段 D 的真窗口验收状态（待补）

2026-11-21 尝试用 kwin-mcp 在真实桌面验收「`Ctrl+Shift+A` agent 选择浮层」时，桌面进入 KScreenLocker 锁屏（active window 变为全屏 `kwin_wayland`），键鼠注入无法到达 Jita 窗口；截图 `target/story-shots/` 未留下该场景证据。解锁桌面后需要补：

1. `Ctrl+Shift+A` 打开「选择 agent」浮层，截图确认列出 build / plan（及自定义 agent）。
2. 点「切换到 Plan」，确认状态带 agent 芯片变成 `Plan ⌘⇧A`。
3. 在 composer 输入 `@general 请搜索` 并回车，确认会话以子 agent 路由（notice + 子进程 `JITA_AGENT=general`）。

替代的可见证据（已通过）：`cargo test -p jita --test agent_gui_state`（注册表/选择/提及的状态逻辑）、`cargo test -p jita --test agent_runtime`（CLI + 权限 + 会话日志接入）。
