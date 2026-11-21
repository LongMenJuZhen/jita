# 13 · 前端设计与交互流程

> 本文取代 `docs/09-ui.md` 的三栏聊天式布局。框架为 iced 0.14（`=0.14.0`）。
> 验收方式：在真实桌面上跑窗口，用 kwin-mcp 发键鼠 / 截图，断言落在副作用上（会话目录、工作区文件、`jita status`），不写界面单元测试。
> `docs/12-user-stories.md` 的 S1–S10 是需求输入；本文是重新设计后的实现形态。

## 1. 定位

这不是聊天程序。用户打开 Jita，是为了**让一台机器替他做完一件事，并随时知道它做到哪了**。
界面不是对话的容器，是会话日志的投影：日志里没有的东西，界面上就不该有。

三条原则：

1. **日志即真相。** UI 从不自己记状态：会话列表来自扫描 `*.hlog`，时间线来自重放日志，进度来自 `seq`。关掉再打开、节点被 kill 再重启，界面自然一致——不需要任何"界面状态同步"逻辑。
2. **单一焦点。** 打开就是当前会话。侧栏收成一条窄轨道，细节默认收起。任何时刻屏幕上只有一个主角：用户正在看的那件事。
3. **状态先于内容，且不喧哗。** 顶栏一条细状态带：`● 本机 · epoch 4 · 单机`。单机是中性事实，不是警告；替补是中性分隔，不是红色弹窗。

## 2. 信息架构

```
┌───────────────────────────────────────────────────────────────┐
│ ● 本机 · epoch 4 · 单机                    [凭据 ⌘⇧K] [＋ ⌘N] │  状态带 32px
├──────┬────────────────────────────────────────────┬───────────┤
│ 轨道 │  时间线（正文列最宽 720，居中）             │ 细节抽屉  │
│ 64px │                                            │ 320px     │
│      │  ▸ 用户指令（右对齐轻引用）                 │ ⌘\ 收起   │
│ 会话 │  · write_file a.txt              +12 0.3s  │ 节点/工作区│
│ 点阵 │  ── 14:32 本机重启，从 seq 42 继续 ──       │ /检查点   │
│      │  ▸ 外部操作卡片（琥珀，A 批准 / R 拒绝）    │           │
│      │                                            │           │
├──────┴────────────────────────────────────────────┴───────────┤
│ ⌘ composer  ▸ 给 agent 下一条指令…              ⏎ 发送  ⌘. 停止│  52px
└───────────────────────────────────────────────────────────────┘
```

- **会话轨道**：只有状态点（8px）与序号，悬停 / `⌘1…9` 才展开名字。比 248px 侧栏安静得多，但"有哪几件事"一眼可见。
- **时间线**：默认折叠内部工具调用成一行灰字，点击展开输出；外部操作是琥珀边框卡片（保留 docs/09 原则 3）；替补 / 重启是居中胶囊分隔（原则 4）。`ScrollArea` 贴底。
- **细节抽屉**：`⌘\` 收起，窗口 < 1100px 默认收起。内容来自日志里的 `workspace=T` / `browser=B` 检查点，不另造数据。
- **设置弹窗**（2026-11-21，Codex/ChatGPT 风格）：`⌘⇧K` / 左侧轨道底部 ⚙ 打开，**两栏**（左侧
  分类导航 + 搜索，右侧详情），右上角 `×`、`Esc`、点击遮罩关闭。分类：模型提供方 / 多机 ·
  Cloudflare / 快捷键 / 关于。配置类内容低频、需要专注，用弹窗是合适的；会话时间线仍保留在下面。
- **新建会话：内联**（非弹窗）：`⌘N` 或「＋ 新会话」在**主区域顶部**插入表单（标题 / 工作目录 /
  创建），不遮罩、时间线仍可见。主流 agent（opencode / Claude Code / ChatGPT）都不弹模态窗。
- **浮层**：只保留 agent 选择器。居中、带半透明遮罩、`Esc` 关闭。
- **托盘**（Linux/KDE）：关闭窗口**隐藏到托盘**（`ksni` StatusNotifierItem），进程不退出；托盘左键
  或菜单「显示 Jita」唤回，菜单「退出」才真正退出。iced 0.14 无真正背景高斯模糊，遮罩用深色
  半透明近似（真模糊需独立窗口 + KWin blur 协议，另行评估）。
- **字号档位**整体提升一档：META 12 / SMALL 13 / BODY 14.5 / TITLE 17 / DISPLAY 24，
  设置弹窗与表单控件同步放大。
- **快捷键标签按平台生成**：界面统一用 `key_label()`（`state.rs`）生成，macOS 显示 `⌘`/`⇧`，
  Windows/Linux 显示 `Ctrl`/`Shift`；绑定本身是 iced 的 `Modifiers::COMMAND`（Linux = Ctrl）。
  文档表格里的 `⌘` 均按此规则理解。

## 3. 交互流程

### 首次启动
干净 `$HOME`：轨道空、主区一句「让 agent 做点什么」，下面三个起步动作（新建会话 / 配置模型 / 查看本机状态）。**没有任何演示数据**。状态带写明「单机」与「未配置模型 · 脚本模式」——后者是深色底上的一行小字，不是警告色，但给了去凭据页的入口。

### 新建会话（⌘N）
浮层里两个字段：标题、工作目录（默认 `~/jita/ws/<标题>`，标题空时给序号）。回车即建，轨道出现新点并选中，焦点直接落到 composer。整个过程不用鼠标。

### 下达任务
composer 输入一句话 → 回车。UI 起一个 `jita dev …` 子进程（脚本模式或真实模型，取决于配置），**不阻塞渲染**；用户消息立刻作为时间线里一条轻引用出现（这是日志里的 UserMessage 记录）。

### 看着它跑
`iced::time::every(200ms)` 订阅重放日志，把新记录追加到时间线。工具调用行跟随 `seq` 出现；状态带的 epoch 随日志更新；细节抽屉的检查点随之出现。跑完会话状态从「运行中」变成「最近」。用户不需要刷新。

### 中途打断（⌘.）
kill 掉子进程，时间线出现「已停止」，状态变「最近」。之后仍可在同一会话继续发消息（从日志恢复，不重复已完成步骤）。

### 配模型（⌘⇧K）
浮层字段：启用开关、Base URL、API Key（掩码 + 显示切换）、模型名、System Prompt、回合起点。底部明确写出**当前生效来源**：「环境变量优先」或「本机文件」。保存写 `~/.config/jita/provider.toml`（0600）。一键填入本地 Ollama · qwen3.5 预设。

### 关掉再打开
重启窗口：扫描会话目录恢复轨道与时间线。草稿（composer 里未发送的文字）留在本地 UI 状态文件里，可选恢复。

### 节点重启
日志出现中性分隔「本机重启，从 seq N 继续」；已完成的工具调用不重复。界面不做任何特殊处理——这是日志即真相的直接结果。

## 4. 键盘地图

| 键 | 动作 |
| --- | --- |
| `⌘N` / `Ctrl+N` | 新建会话 |
| `⏎` | 发送指令 |
| `⌘.` / `Ctrl+.` | 停止当前回合 |
| `⌘⇧K` / `Ctrl+Shift+K` | 设置（模型提供方 + 多机 · Cloudflare） |
| `⌘⇧M` / `Ctrl+Shift+M` | 设置 →「多机 · Cloudflare」 |
| `⌘⇧A` / `Ctrl+Shift+A` | 选择 agent |
| `⌘\` / `Ctrl+\` | 收起 / 展开细节抽屉 |
| `Alt+1…9` | 切换会话 |
| `Ctrl+Alt+A` / `Ctrl+Alt+R` | 批准 / 拒绝当前外部操作（避开裸字符键，见下） |
| `Esc` | 关闭浮层 / 返回会话 / 清空输入 |
| `/` | composer 命令提示 |

所有高频动作都能不用鼠标完成——这也是真窗口验收用键鼠注入而不是脆弱坐标点击的前提。

### 快捷键管理（Zed 风格 keymap，2026-11-21）

- **文件**：`~/.config/jita/keymap.json`（与 `provider.toml` 同目录；`JITA_KEYMAP` 可直接指定）。
  JSON 数组，每项 `{ "context": ..., "bindings": { ... } }`：

  ```json
  [
    { "bindings": { "secondary-shift-m": "settings.multi_node" } },
    { "context": "Settings", "bindings": { "ctrl-alt-w": "settings.close" } },
    { "context": "Global", "bindings": {
        "ctrl-k ctrl-m": "settings.multi_node",
        "secondary-shift-m": null,
        "linux": { "ctrl-alt-p": "session.new" },
        "macos": { "cmd-alt-p": "session.new" }
    } }
  ]
  ```

- **语法**（对齐 Zed 核心子集）：
  - **chord**：空格分隔的多键序列（`ctrl-k ctrl-m`）；修饰键 `ctrl-` / `alt-` /
    `shift-` / `secondary-` / `cmd-`；`secondary` 在 macOS 是 `⌘`、其它平台是 `Ctrl`。
    也兼容旧式 `+` 分隔（`ctrl+shift+k`）。
  - **context**：`Global`（省略即此）/ `Sessions` / `Settings` / `Overlay`，
    支持 `!`、`&&`、`||`、括号（如 `Sessions && !Overlay`）。
  - **平台块**：`"linux"` / `"macos"` / `"windows"` 嵌套 bindings，按当前平台展开。
  - **禁用**：`null`（与普通绑定同优先级，可压过默认）。
  - **优先级**：同 context 下后定义者优先；context 更具体者优先；用户规则在默认规则之后。
  - **前缀冲突**：等待 1 秒（与 Zed 一致），状态带显示 `Ctrl+K …`。
- **动作 id**：`settings.open`、`settings.multi_node`、`settings.close`、`agent.select`、
  `session.new`、`session.stop`、`session.approve`、`session.reject`、`session.select_digit`、
  `inspector.toggle`、`completion.tab`（设置页按 group 列出）。
- **设置页**：列出每个动作的生效 chord / context / 来源（默认、用户）、`已禁用` 标记；
  「打开 keymap.json」按钮；坏 JSON、未知 action、未知 context、真冲突（两条用户 action
  抢同一 chord）都有红色提示。
- **诚实边界**（相对 Zed，不支持的如实标注）：context 树（`>`）与属性（`os == ...`）、
  `fn-`、`use_key_equivalents`、`SendKeystrokes`、动作参数、可配置 chord 超时。
- **迁移**：旧 `shortcuts.toml` 不再读取；等价写法见上方 JSON 示例。

## 5. 视觉语言

沿用 `docs/ui/mockups/tokens.css` 的数值，翻译成 `gui::theme` 模块，组件样式只从它取值，不散落魔法数：

- **配色**：中性灰底，表面越浮越亮（窗口 → 面板 → 卡片）。唯一交互强调色深色 `#8fa3ff` / 浅色 `#4a5fd9`。状态色只表达状态：绿=在跑 / 已同步，琥珀=需要你 / 外部，红=失败，灰=单机 / 离线。
- **主题**：跟随系统深浅色（iced `Theme` + `theme::Base`），默认深色。
- **字体**：显式加载 Noto Sans CJK SC（中文，避免方块）与 JetBrains Mono（代码 / 标识符）。字号五档 11.5 / 12.5 / 13.5 / 15 / 20，行高 1.55。
- **间距**：4 的倍数；圆角控件 6、卡片 8、气泡 12。
- **动效**：克制。只在浮层开关与抽屉收起做短过渡，替补不做闪烁。
- **重绘**：空闲不持续重绘；订阅只在有会话在跑时以 200ms 轮询，其余 1s。

## 6. 状态模型（Elm）

```
State ──view──> Element<Message>
  ▲                  │
  │ update()          │ 用户动作 / 订阅 Tick / 子进程完成
  └──────────────────┘
```

- `Message`：键盘、按钮、输入、表单、`Tick`、`AgentExited`、`ConfigSaved`、`OpenOverlay`…
- `NodeHandle`：封装与节点的通信。会话创建 / 运行 = 起 `jita dev` 子进程（`current_exe()`），停止 = kill；刷新 = 扫描目录 + `session_log::replay`。UI 不直接持有 agent 状态。
- 凭据读写复用 `jita_core::config`（与守护进程同一份代码），不随界面框架变化。
- 界面无单元测试：真窗口验收脚本 `scripts/desktop-story.sh` 负责启动、发键、截图、断言副作用。

## 7. 验收

在用户当前 KDE Plasma 桌面（kwin-mcp live session）：

1. `scripts/desktop-story.sh` 启动 `jita`（隔离 `$HOME` 与会话目录，不污染用户数据）。
2. kwin-mcp 截图首帧 → 断言有无演示数据、状态带文字（截图给人看，不做像素对比）。
3. `keyboard_key ctrl+n` → `keyboard_type_unicode` 输入中文标题 → 回车 → 输入任务 → 回车。
4. 轮询 `jita status` 与工作区文件，断言会话日志、`a.txt`、`seq` 增长。
5. 每个关键步骤留一张截图到 `docs/story-shots/`，进程正常退出。
6. 环境缺失（无 kwin-mcp / 无桌面）时明确打印跳过原因，不悄悄算通过。

S1–S3、S5–S7 由这条脚本覆盖；S4（外部操作批准）与多机故事（S11）需要脚本里含外部步骤与多节点环境，列在后续。
