//! clap 命令定义（文档 11 第 2 节）：`--help` 只面向用户，
//! 开发 / 验收夹具全部收进 `dev` 子命令。

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "jita", about = "Jita：设备 agent 环境池的本机节点与客户端")]
pub struct Cli {
    /// 渲染这么多帧后自动关窗（窗口验收测试用，不在 --help 显示）
    #[arg(long, hide = true)]
    pub smoke_frames: Option<usize>,
    /// 启动时打开「凭据」配置页（窗口验收测试用，不在 --help 显示）
    #[arg(long, hide = true)]
    pub open_settings: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// 无头节点，前台运行（Ctrl-C 退出）。会话目录默认 $HOME/jita/sessions，
    /// 可用 JITA_SESSIONS_DIR 或 --dir 覆盖
    Daemon {
        /// 会话目录（默认 $HOME/jita/sessions）
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// 打印本机节点与会话列表（读本机状态，不要求 daemon 在跑）
    Status {
        /// 会话目录（默认 $HOME/jita/sessions）
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// 开发与验收子命令（不面向最终用户）
    Dev {
        #[command(subcommand)]
        command: DevCommand,
    },
    /// 多机：部署 / 查看 / 销毁 Cloudflare coordinator（文档 13）
    Cloud {
        #[command(subcommand)]
        command: CloudCommand,
    },
    /// agent 定义、工具与运行（文档 15）
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// 面向 agent 的 MCP stdio 服务（文档 00 第三节）
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// 直接执行一条 OperationRequest JSON（脚本 / 验收用）
    Op {
        /// 完整 OperationRequest JSON（含 request_id、actor、op）
        request: String,
        /// 会话目录（默认 $HOME/jita/sessions）
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum McpCommand {
    /// 在 stdin/stdout 上提供 MCP 工具服务
    Serve {
        /// 会话目录（默认 $HOME/jita/sessions）
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum AgentCommand {
    /// 列出全部 agent（内置 + 自定义）
    List,
    /// 查看一个 agent 的定义与权限规则
    Show { id: String },
    /// 列出可用工具（按 agent 权限过滤）
    Tools {
        #[arg(long)]
        agent: Option<String>,
    },
    /// 用指定 agent 跑一个会话
    Run {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long, default_value_t = 3)]
        steps: usize,
        #[arg(long)]
        agent: Option<String>,
    },
    /// 为会话生成标题（确定性 fallback + title agent 提示词）
    Title {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        /// 用配置的真实模型生成（否则确定性 fallback）
        #[arg(long)]
        model: bool,
    },
    /// 生成 PR 式会话摘要
    Summary {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        /// 用配置的真实模型生成（否则确定性 fallback）
        #[arg(long)]
        model: bool,
    },
    /// 压缩会话上下文（早期消息折叠、最近消息保留）
    Compact {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long, default_value_t = 8000)]
        max_chars: usize,
        /// 用配置的真实模型生成（否则确定性折叠）
        #[arg(long)]
        model: bool,
    },
    /// 权限规则与待批准请求（文档 15 阶段 G）
    Permission {
        #[command(subcommand)]
        command: PermissionCommand,
    },
    /// 子任务（task 工具登记）列表与真实子会话
    Subtask {
        #[command(subcommand)]
        command: SubtaskCommand,
    },
    /// 打印解析后的 config.toml（文档 15 阶段 H）
    Config,
}

#[derive(Subcommand)]
pub enum PermissionCommand {
    /// 列出持久规则；给了 --session/--dir 时一并列出会话日志里的待批准请求
    List {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// 添加一条持久化 allow 规则（「总是允许」）
    Allow { action: String, resource: String },
    /// 添加一条持久化 deny 规则
    Deny { action: String, resource: String },
    /// 删除匹配的持久规则
    Remove { action: String, resource: String },
    /// 回复一个待批准请求：once / always / reject
    Reply {
        id: String,
        #[arg(long, default_value = "once")]
        reply: String,
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
    },
    /// 只判定不询问（文档 15 阶段 P，对齐 opencode allows/assertNotDenied/Unattended）：
    /// 输出 effects / allows / assert_not_denied / blocked 结构化结果
    Check {
        #[arg(long)]
        action: String,
        #[arg(long)]
        resource: String,
        /// 额外资源（可重复 --more），模拟 opencode 的多资源求值
        #[arg(long = "more")]
        more: Vec<String>,
        /// 无人值守规则：allow（放行）/ deny（无人可批准）
        #[arg(long)]
        unattended: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum SubtaskCommand {
    /// 列出 task 工具登记的子任务
    List {
        #[arg(long)]
        dir: PathBuf,
    },
    /// 用登记的子 agent 真实启动一个子会话（复用 GDK 循环）
    Run {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long)]
        index: usize,
        #[arg(long, default_value_t = 3)]
        steps: usize,
    },
}

#[derive(Subcommand)]
pub enum CloudCommand {
    /// 部署到我的 Cloudflare（API Token 只在内存，不落盘）
    Deploy {
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        account_id: Option<String>,
        #[arg(long)]
        worker_name: Option<String>,
        /// worker-build 产物目录（index.js + index_bg.wasm）
        #[arg(long)]
        bundle: Option<PathBuf>,
        #[arg(long)]
        setup_token: Option<String>,
        /// 本地模拟 Cloudflare API 时用（默认 api.cloudflare.com）
        #[arg(long)]
        api_base: Option<String>,
        #[arg(long)]
        node_name: Option<String>,
    },
    /// 查看当前接入状态（单机 / 多机、健康检查、名册）
    Status,
    /// 退回单机：把 coordinator epoch 导回本地仲裁后删除配置
    Disconnect {
        /// coordinator 不可达时也强制断开（明确接受 epoch 可能倒退）
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// 销毁 coordinator（不可撤销，需 --yes）
    Destroy {
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        account_id: Option<String>,
        #[arg(long)]
        worker_name: Option<String>,
        #[arg(long)]
        api_base: Option<String>,
        #[arg(long, default_value_t = false)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum DevCommand {
    /// 单机 agent：跑一段确定性脚本（不依赖模型 API，便于故障注入）
    ScriptRun {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long, default_value_t = 24)]
        steps: usize,
        #[arg(long, default_value_t = 0)]
        step_delay_ms: u64,
    },
    /// agent 会话：goose-agent 的 StateMachine 驱动同一套会话日志
    AgentRun {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long, default_value_t = 24)]
        steps: usize,
        #[arg(long, default_value_t = 0)]
        step_delay_ms: u64,
        /// 每次工具调用后打 git tree 检查点并写入 workspace hash
        #[arg(long, default_value_t = false)]
        checkpoints: bool,
        /// 工具经 podman exec 在容器里执行
        #[arg(long, default_value_t = false)]
        container: bool,
        /// 经 CDP 导出浏览器登录状态（cookie/localStorage/标签页）
        #[arg(long, default_value_t = false)]
        browser: bool,
        /// 首次运行导入的初始登录状态 JSON（验收用）
        #[arg(long)]
        browser_seed: Option<PathBuf>,
        /// 用 goose-providers 真实调用模型（JITA_PROVIDER_* 或客户端「凭据」页）
        #[arg(long, default_value_t = false)]
        provider: bool,
    },
    /// 重放会话日志并输出 JSON 摘要（验收测试用）
    Replay {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
    },
    /// 校验工作区与最近检查点是否一致（M1 验收用）
    Verify {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
    },
    /// 校验浏览器登录状态与会话日志里的 hash B 一致（M1 验收用）
    BrowserVerify {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
    },
    /// 从加密状态文件把登录状态导入容器里的 Chromium（接管语义，M1 验收用）
    BrowserRestore {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
    },
    /// 容器内 git/gh 薄包装的一次外部副作用（故障注入验收用真实子进程）
    ExternalOp {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        remote: PathBuf,
        #[arg(long)]
        key: String,
        #[arg(long)]
        op: String,
        /// verifiable | unverifiable
        #[arg(long)]
        class: String,
        #[arg(long)]
        command: String,
        #[arg(long)]
        lease_epoch: u64,
        #[arg(long, default_value_t = 0)]
        delay_ms: u64,
    },
    /// TUI 骨架：把会话时间线渲染成文本（M0 的终端视图，后续换成 ratatui）
    Tui {
        #[arg(long)]
        session: String,
        #[arg(long)]
        dir: PathBuf,
    },
    /// 本地模拟 coordinator（文档 13 阶段 4）：不依赖 Cloudflare / node / wrangler，
    /// 支持断网、重启、返回错误、时钟偏移等故障注入
    CoordinatorSim {
        #[arg(long, default_value_t = 8787)]
        port: u16,
        #[arg(long, default_value = "dev-setup-token")]
        setup_token: String,
        /// 状态文件：写盘后重启进程可恢复（模拟 DO 持久化）
        #[arg(long)]
        state: Option<PathBuf>,
        /// 处理 N 次请求后一律返回 503（模拟 coordinator 不可达）
        #[arg(long)]
        fail_after: Option<usize>,
        /// 服务端时钟相对真实时钟的偏移（毫秒，模拟设备时钟不准）
        #[arg(long, default_value_t = 0)]
        clock_skew_ms: i64,
        /// 模拟 DO alarm：租约过期且会话运行中时自动替补给副本最新的热备
        #[arg(long)]
        alarm: bool,
    },
}
