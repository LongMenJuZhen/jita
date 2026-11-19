# Jita

Jita 把自己的设备组成一个 agent 环境池。只有一台设备时功能完整可用；有多台时，agent 在池里跑起来像在一台机器上，任一台掉线，另一台在约 30 秒内从最近的检查点接着跑。你在原生客户端上随时看进度、下指令。

> 设计文档在 `docs/`，实现正按文档推进（当前进度见[里程碑](docs/07-milestones.md)）。
> 上一版实现（Slint 界面的脚本生成工具）在 git 历史里，最后一个提交是 `1a54956`。

## 快速开始

需要 Rust（stable）+ cargo。单机开箱即用，不需要 Cloudflare、不需要联网。

```bash
# 跑一个 agent 会话（脚本模式，不需要任何模型）
cargo run -p harnessd -- m0-run --session s1 \
  --dir ~/jita/sessions --workspace ~/jita/ws --steps 5

# 接本地小模型跑真实推理（需要本机 Ollama，如 qwen3.5:0.8b）
JITA_PROVIDER_BASE_URL=http://127.0.0.1:11434 \
JITA_PROVIDER_MODEL=qwen3.5:0.8b \
JITA_PROVIDER_SYSTEM='You MUST call the write_file tool with a relative filename. Never reply with plain text.' \
JITA_PROVIDER_PROMPT='Write the text hello into a.txt using the write_file tool.' \
cargo run -p harnessd -- gdk-run --session s1 \
  --dir ~/jita/sessions --workspace ~/jita/ws --steps 1 --provider

# 终端里看会话时间线 / 摘要
cargo run -p harnessd -- tui    --session s1 --dir ~/jita/sessions
cargo run -p harnessd -- replay --session s1 --dir ~/jita/sessions

# 原生客户端窗口（egui + wgpu，需要 X11/Wayland）
cargo run -p harness-client --bin jita-client
#   凭据配置页：Ctrl+Shift+K —— 可视化填写模型提供方端点，保存到
#   ~/.config/jita/provider.toml（权限 0600，不经 Cloudflare），harnessd 会读取；
#   环境变量 JITA_PROVIDER_* 优先级更高
```

模型配置两条路任选：`JITA_PROVIDER_*` 环境变量，或客户端「凭据」页保存的 `provider.toml`。
没配端点时去掉 `--provider` 跑脚本模式（确定性循环，适合先跑通 / 故障注入测试）。

跑全部测试与里程碑门槛：

```bash
cargo test --workspace            # 全量测试
./scripts/verify-milestones.sh all  # docs/07 各里程碑验收门槛
./scripts/verify-milestones.sh list  # 只列门槛与命令
```

## 文档

| 文档 | 内容 |
| --- | --- |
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

建议阅读顺序：概览 → 服务模型 → 会话与替补 → 里程碑，其余按需。

## 一句话架构

项目分两层：**框架**负责在设备之间同步和调度，**服务**干具体的活（agent 会话、本地模型、数据库等）。

- **仲裁者**：只管"谁能写"——租约、节点名册。单机时内置在 harnessd 里；多机时是 Cloudflare 上的 coordinator（Workers + Durable Objects，Rust 编译为 WASM），同一份代码。不存任何会话内容。
- **harnessd**（每台节点一个 Rust 二进制）：框架核心（名册、租约、点对点复制、放置、路由、容器、凭据）加上各个服务，第一个服务是 agent 会话（基于 goose 的 GDK）。
- **客户端**（原生 Rust，egui + wgpu）：作为 iroh 节点直连池里的节点。

会话日志、工作区快照、浏览器状态和凭据密文只在你自己的机器之间点对点同步，不上云。

## 代码结构

| crate | 职责 |
| --- | --- |
| `crates/protocol` | 协议类型（会话日志帧、通知、配置契约），可编译到 WASM |
| `crates/arbiter` | 仲裁逻辑（租约、epoch、名册 + 单机本地仲裁 SQLite），单机编进 harnessd、多机编成 WASM 同一份代码 |
| `crates/core` | 框架核心：会话日志、恢复、复制、容器、环境、凭据、浏览器状态、外部副作用闸门（不依赖 goose） |
| `crates/svc-session` | agent 会话服务（goose 的 GDK：agent 循环、模型客户端、对话压缩） |
| `crates/harnessd` | 节点守护进程，组装框架核心 + 仲裁者 + 各服务 |
| `crates/coordinator` / `crates/coordinator-worker` | Cloudflare Workers + Durable Objects 包装（多机形态） |
| `crates/client` | 原生客户端（egui + wgpu），指令收件箱、凭据配置页 |

## 许可证

[GPL v3](LICENSE)
