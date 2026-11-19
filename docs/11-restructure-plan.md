# 11 · 仓库结构重整方案

> 执行者须知：按阶段顺序做，**每个阶段结束时 `cargo test --workspace` 必须全绿**再进入下一阶段，
> 每个阶段单独一个提交。不要顺手改行为；本方案只动结构、命名、入口。
> 与本文冲突的旧文档（`CLAUDE.md`、`AGENTS.md`、README、docs/01/05/10）在阶段 7 统一改。

## 0. 要解决的问题

1. 没有面向用户的入口：`harnessd` 的子命令全是 `m0-run`、`gdk-run` 这类验收夹具，没有 `serve`；
   `jita-client` 显示的是写死的演示数据，没连任何节点。靠 `.cargo/config.toml` 里的 `xgdk`、`xm0` 别名遮掩。
2. 客户端与守护进程拆成两个二进制、两个包。Rust 惯例是一个包，GUI 做成 feature，按目标平台启用。
3. `harnessd` 对 `harness-client` 有无用的正式依赖（src 里一处都没用），导致无头节点也拉 egui/wgpu。
4. `harness-coordinator` 是 8 行空壳；`harnessd/src/lib.rs` 用 `pub use *` 混命名空间，都是为不存在的旧调用方做的兼容。
5. 目录名、包名、二进制名、产品名互不一致（`svc-session` / `harness-session`，`harnessd` / `jita-client`）。
6. 测试全放在 `harnessd/tests/`，里程碑脚本硬编码一串 `cargo test` 命令。
7. 仓库根有环境产生的杂文件，`AGENTS.md` 与 `CLAUDE.md` 重复。

## 1. 目标结构

```
crates/
  protocol/            包名 jita-protocol     不依赖 tokio，可编译到 WASM
  arbiter/             包名 jita-arbiter      仲裁逻辑，不依赖运行时；SQLite 仅非 wasm 目标
  worker/              包名 jita-worker       Cloudflare Workers + DO（原 coordinator-worker），直接依赖 arbiter
  core/                包名 jita-core         框架核心，不依赖 goose；含 config（凭据/provider 配置读写）
  svc-session/         包名 jita-session      agent 会话服务，goose 只出现在这里
  jita/                包名 jita              唯一的用户二进制：节点 + 可选 GUI
```

`jita` 包的 features：

| feature | 默认 | 作用 |
| --- | --- | --- |
| `gui` | 桌面目标默认开 | eframe/egui/wgpu 窗口；`--no-default-features` 即无头构建，不拉图形依赖 |

`gui` 相关依赖写成 `optional = true`，`default = ["gui"]`。服务器/容器用 `cargo build -p jita --no-default-features`。
（不要用 `cfg(target_os)` 硬编码平台，让 feature 决定；CI 的无头构建靠 `--no-default-features`。）

`jita` 包内部模块：

```
src/main.rs        只做参数解析和分发
src/cli.rs         clap 定义
src/node/          节点守护：组装 core + arbiter + session；iroh 监听、处理 ClientRequest
src/link/          原 client 的 CommandInbox、ClientCommand、iroh 直连（node.rs）——"另一台机器上的客户端"用
src/gui/           #[cfg(feature = "gui")]：原 client 的 ui.rs、窗口入口、凭据页的 egui 部分
src/dev/           开发/验收子命令的实现（原 m0-run、gdk-run、replay、verify、browser-*、external-op、tui）
tests/             原 harnessd/tests/* 与 client/tests/*（见阶段 6）
```

## 2. 用户命令设计（`jita --help` 只展示这些）

| 命令 | 含义 |
| --- | --- |
| `jita` | 无参数：启动本机节点并（有 `gui` feature 时）打开窗口；无 `gui` 时等同 `jita daemon` |
| `jita daemon` | 无头节点，前台运行，Ctrl-C 退出 |
| `jita status` | 打印本机节点、会话列表、当前 driver/epoch（读本机状态，不要求 daemon 在跑时报明确错误） |
| `jita dev <子命令>` | 开发与验收用，`--help` 里标注，不进 README 快速开始 |

`jita dev` 的子命令把原名去掉里程碑前缀，一一对应：

| 原命令 | 新命令 |
| --- | --- |
| `m0-run` | `jita dev script-run` |
| `gdk-run` | `jita dev agent-run` |
| `replay` | `jita dev replay` |
| `verify` | `jita dev verify` |
| `browser-verify` / `browser-restore` | `jita dev browser-verify` / `jita dev browser-restore` |
| `external-op` | `jita dev external-op` |
| `tui` | `jita dev tui` |

参数、行为保持原样，只改名和位置。

## 3. 分阶段步骤

### 阶段 1：删多余依赖与兼容壳（最小风险）

1. `harnessd/Cargo.toml` 删除正式依赖里的 `harness-client`（dev-dependencies 里保留，等阶段 2 再处理）。
2. 删除 `crates/coordinator`；`coordinator-worker` 改为直接依赖 `harness-arbiter`，源码里 `harness_coordinator::` 全部替换；workspace members 与 `[workspace.dependencies]` 同步删除。
3. 删除 `harnessd/src/lib.rs` 里的 `pub use harness_core::*; pub use harness_session::*;`，`harnessd` 的测试和 `main.rs` 改为 `use harness_core::…` / `use harness_session::…` 明确引用。lib 若因此为空则一并删掉。
4. 验收：`cargo test --workspace` 全绿；`cargo tree -p harnessd -e normal | grep -E "eframe|egui"` 无输出。

### 阶段 2：配置逻辑从客户端挪出

1. 看 `client/src/settings.rs`：把与 egui 无关的部分（`SettingsState` 数据、读写 `~/.config/jita/provider.toml`、权限 0600、校验）挪到 `harness-core` 新模块 `config`；egui 绘制部分留在客户端。
2. `svc-session/provider.rs` 读取配置改用 `harness_core::config`，不再自己解析 toml 细节。
3. `harnessd/tests/provider_config.rs` 改引用 `harness_core::config`，从 `harnessd` 的 dev-dependencies 删除 `harness-client`。
4. 验收：全绿；`harnessd` 不再以任何形式依赖 `harness-client`。

### 阶段 3：合并为单一 `jita` 包

1. 新建 `crates/jita`，包名 `jita`，二进制名 `jita`。把 `harnessd/src/main.rs` 的命令拆进 `cli.rs` 与 `dev/`，按第 2 节的名称改名；把 `client` 的 `lib.rs`（`CommandInbox`、`ClientCommand` 等）与 `node.rs` 挪进 `link/`，`ui.rs`、`bin/jita-client.rs`、settings 的 egui 部分挪进 `gui/`。
2. 依赖按 feature 拆分：eframe、egui 标 `optional`，`gui = ["dep:eframe", "dep:egui"]`，`default = ["gui"]`。`gui/` 模块用 `#[cfg(feature = "gui")]` 包住。
3. 删除 `crates/harnessd` 与 `crates/client`（用 `git mv` 保留历史）。其中的 tests 先整体挪到 `crates/jita/tests/`，测试里调用二进制的地方（`CARGO_BIN_EXE_harnessd`、命令行参数 `m0-run` 等）同步改成 `CARGO_BIN_EXE_jita` 与 `dev script-run` 等新命令。
4. `jita`（无参数）此阶段先做到：有 `gui` 就打开窗口、否则提示用 `jita daemon`；窗口内容暂时还是原演示数据，阶段 4 再接真实数据。
5. 删除 `.cargo/config.toml` 里全部别名（现在 `cargo run` 就能直接跑，workspace 的 `default-members = ["crates/jita"]` 让裸 `cargo run` 可用）。在根 `Cargo.toml` 加 `default-members`。
6. 验收：
   - `cargo test --workspace` 全绿；
   - `cargo build -p jita --no-default-features` 成功且 `cargo tree -p jita --no-default-features | grep -E "eframe|egui|wgpu"` 无输出；
   - `cargo run -- --help` 只出现 `daemon`、`status`、`dev` 与默认窗口说明。

### 阶段 4：让入口名副其实（`daemon` 与 GUI 接真数据）

1. `jita daemon`：启动 iroh 监听（`link` 里的 `CLIENT_ALPN`），处理 `ClientRequest::{Command, ListSessions}`；会话目录用 `--dir`，默认 `~/jita/sessions`（用 `std::path` 和 `dirs`/`std::env` 取家目录，不拼字符串）。
2. `jita status`：直接扫会话目录，输出会话列表与 last_seq，不需要 daemon。
3. GUI：与节点同进程，`AppState` 的会话列表、driver、epoch 来自本机节点而不是写死数据。远端节点的接入沿用 `link` 的 iroh 直连，不在本阶段做。
4. 新增集成测试：起 `jita daemon` 子进程，用 `link` 客户端发 `ListSessions` 与带 `request_id` 的指令，断言去重生效。
5. 验收：新测试通过；`jita-client` 里不再有写死的 `my-pool`、`mac-vm`。

### 阶段 5：命名统一与服务归位

1. 包名改为 `jita-protocol`、`jita-arbiter`、`jita-core`、`jita-session`、`jita-worker`，目录 `crates/coordinator-worker` 改为 `crates/worker`；全工作区 `harness_xxx` 引用替换为 `jita_xxx`；`[workspace.dependencies]` 同步。
2. `core/src/local_models.rs`（727 行端侧模型）拆成新 crate `crates/svc-local-models`（包名 `jita-local-models`），与 `svc-session` 一样是"服务"，`core` 不再包含它；`jita` 包用 feature `local-models`（默认开）接入。
3. 验收：全绿；`grep -rn "harness[_-]" crates --include=*.rs --include=Cargo.toml` 无残留（注释里的历史说明除外，需要时改写）。

### 阶段 6：测试与里程碑门槛

1. 把只测单个 crate 行为的测试挪回该 crate 的 `tests/`（如会话日志/检查点相关到 `core`，仲裁相关到 `arbiter`），`jita/tests/` 只留需要整个二进制的端到端测试。
2. 里程碑门槛改为按测试名分组：测试函数名加 `m0_`/`m1_`… 前缀（或用 `#[ignore = "faultinject"]` 把需要 root/netns 的 `netns_failover` 归入故障注入组），`scripts/verify-milestones.sh` 只用 `cargo test <前缀>` 过滤，不再硬编码文件名。
3. 验收：`./scripts/verify-milestones.sh list` 能列出每个门槛；`all` 仍能跑完（需要 root 的组在无权限时明确跳过并打印原因，而不是悄悄通过）。

### 阶段 7：清理与文档同步

1. 根目录清理：把 `.bashrc`、`.bash_profile`、`.profile`、`.gitconfig`、`.gitmodules`、`.mcp.json`、`.ripgreprc`、`.vscode`、`.claude`、`.cargo` 中**不属于项目**的加进 `.gitignore`，不要删用户文件，不确定的先问。
2. `AGENTS.md` 与 `CLAUDE.md` 只保留一份完整内容，另一份写一句"见 CLAUDE.md"。
3. 更新 `CLAUDE.md`「建议的仓库结构」、README「快速开始」与「代码结构」、`docs/01`、`docs/05`、`docs/07`、`docs/10` 里涉及 `harnessd`、`jita-client`、crate 名的地方。README 快速开始改成：

   ```bash
   cargo run                      # 窗口（默认）
   cargo run -- daemon            # 无头节点
   cargo run -- status
   cargo build -p jita --no-default-features   # 无图形依赖的构建
   ```

4. 验收：`grep -rn "harnessd\|jita-client\|m0-run\|gdk-run" . --include=*.md --include=*.sh --include=*.toml` 无残留（里程碑历史描述除外，须保持准确）。

## 4. 不要做的事

- 不改仲裁、会话日志、恢复、重做规则的任何逻辑；这是正确性核心（docs/02）。
- 不引入 goose 到 `core`、`protocol`、`arbiter`；`protocol` 与 `arbiter` 保持能编译到 `wasm32`（`cargo check -p jita-arbiter --target wasm32-unknown-unknown`，目标没装就跳过但在提交说明里写明）。
- 不为"兼容旧路径"保留重导出壳。
- 不把任何会话内容、凭据写进 Cloudflare 相关代码。

## 5. 约定

- 注释用中文；文件路径一律用 `std::path::{Path, PathBuf}`，不拼字符串。
- 只被一个函数用到的变量、常量放进函数体。
- 每阶段一个提交，提交信息说明阶段号；提交末尾带 `Co-Authored-By: Claude Sonnet 5.5 <noreply@anthropic.com>`。
- 任何阶段若发现与本文假设不符（例如 `settings.rs` 的拆分点不清晰），停下来写明情况，不要硬改。
