//! 状态与消息（Elm）：`State` / `Message` / `update`。
//! 界面不持有 agent 状态，只投影节点日志；没有界面单元测试（按用户决定）。

use iced::{Task, keyboard};
use jita_agent::definition::{AgentInfo, AgentRegistry};
use jita_core::config::{
    CoordinatorSettings, SettingsState, load as load_config, save as save_config,
};
use jita_protocol::ops::{Decision, SessionSummary};
use jita_protocol::{ProviderSettings, TaskMetrics};
use std::collections::HashSet;
use std::io;
use std::path::PathBuf;
use std::time::Instant;

use crate::gui::keys::{KeyMap, Shortcut};
use crate::gui::node::{NodeHandle, StopReport, TimelineRow};
use crate::node::ops::{PendingHuman, PendingKind};
use crate::node::default_sessions_dir;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Overlay {
    None,
    Settings,
    AgentSelect,
}

/// 设置弹窗的分类（左侧导航，Codex/ChatGPT 风格两栏）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    Provider,
    Cloud,
    Shortcuts,
    About,
}

/// `jita cloud status` 的投影（界面只读这个，不自己造状态）。
#[derive(Clone, Debug, Default)]
pub struct CloudSnapshot {
    pub mode: String,
    pub url: String,
    pub pool_id: String,
    pub node: String,
    pub healthy: bool,
    pub nodes: Vec<String>,
    pub note: String,
}

impl CloudSnapshot {
    pub fn from_value(v: &serde_json::Value) -> Self {
        Self {
            mode: v["mode"].as_str().unwrap_or("single").to_owned(),
            url: v["url"].as_str().unwrap_or_default().to_owned(),
            pool_id: v["pool_id"].as_str().unwrap_or_default().to_owned(),
            node: v["node"].as_str().unwrap_or_default().to_owned(),
            healthy: v["health"]["ok"].as_bool().unwrap_or(false),
            nodes: v["nodes"]
                .as_array()
                .unwrap_or(&vec![])
                .iter()
                .filter_map(|n| n["name"].as_str().map(str::to_owned))
                .collect(),
            note: v["note"].as_str().unwrap_or_default().to_owned(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CloudUi {
    pub snapshot: CloudSnapshot,
    /// API Token 只在内存，用完即清，不落盘不进日志
    pub token: String,
    pub show_token: bool,
    /// 可留空：留空时由 `jita cloud deploy` 调 /accounts 自动取第一个
    pub account_id: String,
    /// Worker 名；冒烟/多环境建议用唯一名
    pub worker_name: String,
    /// worker-build 产物目录（index.js + index_bg.wasm）。发布版嵌入包后可留空
    pub bundle: String,
    /// 默认官方 API；本地模拟/测试时可改
    pub api_base: String,
    /// 高级配置项展开（开发版需要填包目录，默认展开）
    pub advanced: bool,
    /// 销毁 Worker 的二次确认
    pub destroy_confirm: bool,
    pub join_url: String,
    pub note: String,
    pub busy: bool,
    pub last_poll: Option<Instant>,
}

impl Default for CloudUi {
    fn default() -> Self {
        Self {
            snapshot: CloudSnapshot::default(),
            token: String::new(),
            show_token: false,
            account_id: String::new(),
            worker_name: "jita-coordinator".into(),
            bundle: String::new(),
            api_base: String::new(),
            advanced: true,
            destroy_confirm: false,
            join_url: String::new(),
            note: String::new(),
            busy: false,
            last_poll: None,
        }
    }
}

pub struct State {
    pub node: NodeHandle,
    pub sessions: Vec<SessionSummary>,
    pub selected: Option<String>,
    pub timeline: Vec<TimelineRow>,
    /// 执行器当前持有子进程的会话（含正在停止的宽限窗口）。
    pub running_sessions: HashSet<String>,
    /// 已收到 StopTurn、还在 15 秒宽限窗口里的会话。
    pub stopping_sessions: HashSet<String>,
    /// 当前按住的修饰键：Ctrl 组合键（如 Ctrl+.）在输入框里会被当成字符插入，
    /// 按住 Ctrl（且没有 Alt，避开 AltGr）时忽略输入框的文字变化。
    pub modifiers: keyboard::Modifiers,
    /// 所有会话里仍待人工处理的项；侧栏「需要你处理」直接消费这份列表。
    pub pending: Vec<PendingHuman>,
    /// 当前会话的速度指标，直接取日志里的最后一条快照。
    pub metrics: TaskMetrics,
    /// 当前回合的模型降级说明；下一条用户消息自然清掉。
    pub degraded: Option<String>,
    /// 当前回合的外部操作暂停说明；恢复/新回合后消失。
    pub external_paused: Option<String>,
    /// 当前会话由哪个节点驱动（多机接力后可能不是本机）
    pub driver: Option<String>,
    /// 本回合有外部操作在没有热备在线时执行
    pub replica_absent: bool,
    pub draft: String,
    pub overlay: Overlay,
    /// 设置弹窗的分类
    pub settings_tab: SettingsTab,
    /// 设置弹窗左侧搜索
    pub settings_search: String,
    /// 新建会话表单（内联在主区域顶部，非弹窗）
    pub new_session_open: bool,
    /// 托盘命令接收端（Linux；关闭窗口隐藏后由托盘唤回）
    pub tray_rx: Option<
        std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<crate::gui::tray::TrayCommand>>>,
    >,
    /// 快捷键映射（默认 + `keymap.conf`；启动时加载一次）
    pub keys: KeyMap,
    pub settings: SettingsState,
    pub new_title: String,
    pub new_workspace: String,
    pub notice: Option<String>,
    pub inspector_open: bool,
    pub config_path: PathBuf,
    pub config_source: String,
    /// 「多机」页状态（文档 13 第 8 节）
    pub cloud: CloudUi,
    /// 文档 15：agent 注册表与当前 agent
    pub agent_registry: AgentRegistry,
    pub agent_id: String,
    /// 命令面板式的提示（composer 里输入 / 时）
    pub slash_hint: bool,
    /// 文档 15 阶段 F：@ 提及补全候选（hidden 不进补全）
    pub mentions: Vec<String>,
    /// 草稿写盘失败只提示一次，避免每次按键都覆盖 notice。
    draft_error_notified: bool,
}

impl State {
    pub fn new() -> Self {
        let dir = default_sessions_dir();
        let config_path = jita_protocol::provider_config_path();
        let mut settings = SettingsState::load_default();
        let config_source = source_label(&settings.settings, &config_path);
        // 会话列表、待人工项与时间线都从同一个执行器读取，避免界面另建一套状态。
        let node = NodeHandle::new(dir);
        let sessions = node.sessions();
        let selected = sessions.first().map(|s| s.session_id.clone());
        let projection = selected.as_deref().map(|s| node.projection(s));
        let timeline = projection
            .as_ref()
            .map(|p| p.rows.clone())
            .unwrap_or_default();
        let metrics = projection.as_ref().map(|p| p.metrics).unwrap_or_default();
        let degraded = projection.as_ref().and_then(|p| p.degraded.clone());
        let external_paused = projection
            .as_ref()
            .and_then(|p| p.external_paused.clone());
        let driver = projection.as_ref().and_then(|p| p.driver.clone());
        let replica_absent = projection.as_ref().is_some_and(|p| p.replica_absent);
        let draft = selected
            .as_deref()
            .map(|s| load_draft(&node.dir, s))
            .unwrap_or_default();
        let pending = node.pending_humans();
        let running_sessions = node.running_sessions().into_iter().collect();
        let stopping_sessions = node.stopping_sessions().into_iter().collect();
        settings.status.clear();
        // 文档 15 阶段 H：config.toml 的内联 agents/全局权限/default_agent，
        // 与 CLI（`agent_cli::load`）和运行时（`AgentRuntime`）保持一致。
        let cfg = jita_agent::config::AgentConfig::load(
            &std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        );
        let mut agent_registry = AgentRegistry::builtins();
        let project = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let _ = agent_registry.load_default(&project);
        for a in cfg.inline_agents() {
            if a.disabled {
                agent_registry.agents.remove(&a.id);
            } else {
                agent_registry.agents.insert(a.id.clone(), a);
            }
        }
        if let Some(id) = &cfg.default_agent {
            if agent_registry.get(id).is_some_and(|a| a.is_selectable()) {
                agent_registry.default_id = id.clone();
            }
        }
        if let Some(global) = &cfg.permissions {
            for a in agent_registry.agents.values_mut() {
                a.permissions.extend(global.clone());
            }
        }
        let default_agent_id = agent_registry.default_id.clone();
        Self {
            node,
            sessions,
            selected,
            timeline,
            running_sessions,
            stopping_sessions,
            modifiers: keyboard::Modifiers::default(),
            pending,
            metrics,
            degraded,
            external_paused,
            driver,
            replica_absent,
            draft,
            overlay: Overlay::None,
            settings_tab: SettingsTab::Provider,
            settings_search: String::new(),
            new_session_open: false,
            tray_rx: None,
            keys: KeyMap::load(),
            settings,
            new_title: String::new(),
            new_workspace: String::new(),
            notice: None,
            inspector_open: false,
            config_path,
            config_source,
            cloud: CloudUi::default(),
            agent_registry,
            agent_id: std::env::var("JITA_AGENT").unwrap_or(default_agent_id),
            slash_hint: false,
            mentions: Vec::new(),
            draft_error_notified: false,
        }
    }

    pub fn agent(&self) -> Option<&AgentInfo> {
        self.agent_registry.get(&self.agent_id)
    }

    pub fn running(&self) -> bool {
        self.selected
            .as_deref()
            .is_some_and(|session| self.running_sessions.contains(session))
    }

    pub fn stopping(&self) -> bool {
        self.selected
            .as_deref()
            .is_some_and(|session| self.stopping_sessions.contains(session))
    }

    pub fn is_running(&self, session: &str) -> bool {
        self.running_sessions.contains(session)
    }

    pub fn is_stopping(&self, session: &str) -> bool {
        self.stopping_sessions.contains(session)
    }

    pub fn session(&self, session: &str) -> Option<&SessionSummary> {
        self.sessions
            .iter()
            .find(|s| s.session_id == session)
    }

    pub fn session_title(&self, session: &str) -> String {
        self.session(session)
            .map(|s| s.title.clone())
            .unwrap_or_else(|| session.to_owned())
    }

    /// 当前会话的待人工项；侧栏与时间线使用同一份日志投影。
    pub fn pending_for(&self, session: &str) -> impl Iterator<Item = &PendingHuman> {
        self.pending.iter().filter(move |p| p.session_id == session)
    }

    pub fn selected_epoch(&self) -> u64 {
        self.sessions
            .iter()
            .find(|s| Some(&s.session_id) == self.selected.as_ref())
            .map(|s| s.epoch)
            .unwrap_or(0)
    }

    pub fn configured(&self) -> bool {
        self.settings.settings.enabled && !self.settings.settings.base_url.trim().is_empty()
    }

    pub fn refresh(&mut self) {
        self.sessions = self.node.sessions();
        let selected_exists = self
            .selected
            .as_deref()
            .is_some_and(|id| self.sessions.iter().any(|s| s.session_id == id));
        if !selected_exists {
            // 选中的会话被删掉或首次启动没有选中时，落到第一个会话并恢复它的草稿。
            let next = self.sessions.first().map(|s| s.session_id.clone());
            if next != self.selected {
                self.selected = next;
                self.draft = self
                    .selected
                    .as_deref()
                    .map(|s| load_draft(&self.node.dir, s))
                    .unwrap_or_default();
                self.slash_hint = false;
                self.mentions.clear();
            }
        }
        self.pending = self.node.pending_humans();
        self.running_sessions = self.node.running_sessions().into_iter().collect();
        self.stopping_sessions = self.node.stopping_sessions().into_iter().collect();
        if let Some(session) = self.selected.clone() {
            let projection = self.node.projection(&session);
            self.timeline = projection.rows;
            self.metrics = projection.metrics;
            self.degraded = projection.degraded;
            self.external_paused = projection.external_paused;
            self.driver = projection.driver;
            self.replica_absent = projection.replica_absent;
        } else {
            self.timeline.clear();
            self.metrics = TaskMetrics::default();
            self.degraded = None;
            self.external_paused = None;
            self.driver = None;
            self.replica_absent = false;
        }
    }
}

fn source_label(settings: &ProviderSettings, _path: &PathBuf) -> String {
    if std::env::var("JITA_PROVIDER_BASE_URL")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        "环境变量优先".into()
    } else if settings.enabled && !settings.base_url.trim().is_empty() {
        "本机文件".into()
    } else {
        "未配置 · 脚本模式".into()
    }
}

#[derive(Clone, Debug)]
pub enum Message {
    Tick,
    /// 用户点了窗口关闭：隐藏到托盘，不退出
    WindowCloseRequested(iced::window::Id),
    Event(iced::Event),
    Draft(String),
    /// Esc 清空输入并删除本机保存的草稿。
    ClearDraft,
    Submit,
    StopTurn,
    /// 停止在后台线程完成；15 秒宽限窗口不能阻塞渲染线程。
    /// 结果携带会话 id，失败时也能清掉「正在停止」标记，不留下假状态。
    StopDone {
        session_id: String,
        result: Result<StopReport, String>,
    },
    SelectSession(String),
    ToggleInspector,
    OpenNewSession,
    NewTitle(String),
    NewWorkspace(String),
    CreateSession,
    OpenSettings,
    CloseOverlay,
    SettingsEnabled(bool),
    SettingsBaseUrl(String),
    SettingsApiKey(String),
    SettingsModel(String),
    SettingsSystem(String),
    SettingsKickoff(String),
    SettingsToggleKey,
    SettingsPreset,
    SettingsFromEnv,
    SettingsSave,
    SettingsReload,
    SettingsTest,
    // 「多机」页（文档 13 第 8 节）
    OpenMultiNode,
    CloseSettings,
    // agent 选择（文档 15）
    OpenAgentSelect,
    SelectAgent(String),
    PickMention(String),
    /// 文档 15 阶段 G：权限卡片「总是允许」→ 持久化 allow 规则
    PermissionAlways { action: String, resource: String },
    CloudToken(String),
    CloudToggleToken,
    CloudAccountId(String),
    CloudWorkerName(String),
    CloudBundle(String),
    CloudApiBase(String),
    CloudToggleAdvanced,
    CloudDestroyRequest,
    CloudDestroyConfirm,
    CloudDestroyCancel,
    CloudOpenTokenPage,
    CloudOpenDashboard,
    OpenKeymap,
    SettingsTab(SettingsTab),
    SettingsSearch(String),
    CloudJoinUrl(String),
    CloudRefresh(CloudSnapshot),
    /// 丢弃当前选中的分叉会话
    DiscardFork,
    CloudDeploy,
    CloudJoin,
    CloudTest,
    CloudDisconnect,
    CloudActionDone(String),
    /// 时间线/侧栏里的精确批准：只处理这条权限请求对应的 intent_key。
    DecidePermission {
        session_id: String,
        intent_key: String,
        action: String,
        resources: Vec<String>,
        approve: bool,
    },
    Approve,
    Reject,
    Noop,
}

pub fn update(state: &mut State, message: Message) -> Task<Message> {
    match message {
        Message::Tick => {
            // 托盘命令（显示窗口 / 退出）：订阅刷新或 1 秒兜底时顺带检查；
            // 托盘仍是 std mpsc，不额外引入运行时通道。
            if let Some(cmd) = state
                .tray_rx
                .as_ref()
                .and_then(|rx| rx.lock().ok().and_then(|rx| rx.try_recv().ok()))
            {
                return match cmd {
                    crate::gui::tray::TrayCommand::Show => show_window(),
                    crate::gui::tray::TrayCommand::Quit => iced::exit(),
                };
            }
            state.refresh();
            // coordinator 状态：设置页（含「多机 · Cloudflare」分区）打开时每 5 秒刷新，
            // 平时每 30 秒刷新，启动后第一次立即刷新。顶栏的单机 / 多机、热备节点都读它；
            // 原来只在设置页打开时刷新，主窗口配置了多机也一直显示「单机」。
            let every = if state.overlay == Overlay::Settings { 5 } else { 30 };
            if !state.cloud.busy
                && state
                    .cloud
                    .last_poll
                    .map(|t| t.elapsed().as_secs() >= every)
                    .unwrap_or(true)
            {
                state.cloud.last_poll = Some(Instant::now());
                return refresh_cloud();
            }
            Task::none()
        }
        Message::Event(event) => handle_event(state, event),
        Message::Draft(text) => {
            if shortcut_echo(state, &text) {
                // Ctrl+符号 是快捷键，不是输入（iced 的输入框会把 Ctrl+. 插成 "."）。
                return Task::none();
            }
            state.slash_hint = text.starts_with('/');
            state.draft = text.clone();
            let mentions = mention_candidates(state, &text);
            state.mentions = mentions;
            save_current_draft(state);
            Task::none()
        }
        Message::ClearDraft => {
            clear_draft(state);
            Task::none()
        }
        Message::PickMention(name) => {
            if let Some(at) = state.draft.rfind('@') {
                state.draft.truncate(at);
                state.draft.push_str(&name);
                state.draft.push(' ');
            }
            state.mentions.clear();
            save_current_draft(state);
            Task::none()
        }
        Message::PermissionAlways { action, resource } => {
            let path = jita_agent::permission::saved_path();
            let mut rules = jita_agent::permission::load_saved(&path);
            rules.push(jita_agent::permission::PermissionRule::new(
                action.clone(),
                resource.clone(),
                jita_agent::permission::PermissionEffect::Allow,
            ));
            match jita_agent::permission::save_saved(&path, &rules) {
                Ok(()) => {
                    state.notice = Some(format!(
                        "已保存「总是允许 {action} {resource}」· 重跑任务即放行"
                    ))
                }
                Err(e) => state.notice = Some(format!("保存权限规则失败：{e}")),
            }
            Task::none()
        }
        Message::Submit => submit(state),
        Message::StopTurn => stop_turn(state),
        Message::DiscardFork => {
            if let Some(session) = state.selected.clone() {
                match state.node.discard_fork(&session) {
                    Ok(moved) => {
                        state.notice = Some(format!("已丢弃分叉 {session}（日志移到 {moved}）"));
                        state.selected = None;
                    }
                    Err(e) => state.notice = Some(format!("丢弃分叉失败：{e}")),
                }
                state.refresh();
            }
            Task::none()
        }
        Message::StopDone {
            session_id,
            result,
        } => {
            // 不论成功失败都退出「正在停止」；失败时继续显示假停止状态会误导人。
            state.stopping_sessions.remove(&session_id);
            match result {
                Ok(report) => {
                    state.notice = Some(if report.forced {
                        "已强制停止（15 秒内未退出）".into()
                    } else if report.had_active_turn {
                        "已停止".into()
                    } else {
                        "当前没有运行回合".into()
                    });
                }
                Err(error) => state.notice = Some(format!("停止失败：{error}")),
            }
            state.refresh();
            Task::none()
        }
        Message::SelectSession(id) => select_session(state, id),
        Message::ToggleInspector => {
            state.inspector_open = !state.inspector_open;
            Task::none()
        }
        Message::OpenNewSession => {
            let n = state.sessions.len() + 1;
            state.new_title = format!("任务 {n}");
            state.new_workspace = default_workspace(&state.new_title).display().to_string();
            state.new_session_open = true;
            state.overlay = Overlay::None;
            // 键盘优先：表单一出现，标题框就有焦点，直接输入 + 回车即可创建。
            iced::widget::operation::focus("new-session-title")
        }
        Message::NewTitle(text) => {
            let ws = default_workspace(&text);
            state.new_workspace = ws.display().to_string();
            state.new_title = text;
            Task::none()
        }
        Message::NewWorkspace(text) => {
            state.new_workspace = text;
            Task::none()
        }
        Message::CreateSession => create_session(state),
        Message::OpenSettings => {
            // 与快捷键 settings.open 一致：再按/再点一次关闭弹窗
            state.overlay = if state.overlay == Overlay::Settings {
                Overlay::None
            } else {
                state.settings.status.clear();
                Overlay::Settings
            };
            Task::none()
        }
        Message::CloseSettings => {
            if state.overlay == Overlay::Settings {
                state.overlay = Overlay::None;
            }
            Task::none()
        }
        Message::SettingsTab(tab) => {
            state.settings_tab = tab;
            Task::none()
        }
        Message::SettingsSearch(text) => {
            state.settings_search = text;
            Task::none()
        }
        Message::CloseOverlay => {
            state.overlay = Overlay::None;
            state.new_session_open = false;
            Task::none()
        }
        Message::SettingsEnabled(v) => {
            state.settings.settings.enabled = v;
            Task::none()
        }
        Message::SettingsBaseUrl(v) => {
            state.settings.settings.base_url = v;
            Task::none()
        }
        Message::SettingsApiKey(v) => {
            state.settings.settings.api_key = v;
            Task::none()
        }
        Message::SettingsModel(v) => {
            state.settings.settings.model = v;
            Task::none()
        }
        Message::SettingsSystem(v) => {
            state.settings.settings.system_prompt = v;
            Task::none()
        }
        Message::SettingsKickoff(v) => {
            state.settings.settings.kickoff_prompt = v;
            Task::none()
        }
        Message::SettingsToggleKey => {
            state.settings.show_api_key = !state.settings.show_api_key;
            Task::none()
        }
        Message::SettingsPreset => {
            state.settings.apply_ollama_preset();
            Task::none()
        }
        Message::SettingsFromEnv => {
            state.settings.fill_from_env();
            Task::none()
        }
        Message::SettingsSave => {
            match save_config(&state.config_path, &state.settings.settings)
                .and_then(|_| state.settings.validate())
            {
                Ok(()) => {
                    state.settings.note(true, format!("已保存到 {}", state.config_path.display()));
                    state.config_source = source_label(&state.settings.settings, &state.config_path);
                }
                Err(e) => state.settings.note(false, format!("保存失败：{e}")),
            }
            Task::none()
        }
        Message::SettingsReload => {
            match load_config(&state.config_path) {
                Ok(s) => {
                    state.settings.settings = s;
                    state.settings.note(true, "已从本机配置重新载入");
                    state.config_source = source_label(&state.settings.settings, &state.config_path);
                }
                Err(e) => state.settings.note(false, format!("载入失败：{e}")),
            }
            Task::none()
        }
        Message::SettingsTest => {
            state.settings.test_connection();
            Task::none()
        }
        Message::OpenMultiNode => {
            // 打开设置弹窗并切到「多机 · Cloudflare」分类
            state.overlay = Overlay::Settings;
            state.settings_tab = SettingsTab::Cloud;
            state.cloud.advanced = true;
            state.cloud.note.clear();
            state.cloud.last_poll = Some(Instant::now());
            refresh_cloud()
        }
        Message::OpenAgentSelect => {
            state.overlay = Overlay::AgentSelect;
            Task::none()
        }
        Message::SelectAgent(id) => {
            let name = state
                .agent_registry
                .get(&id)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| id.clone());
            state.agent_id = id;
            state.overlay = Overlay::None;
            state.notice = Some(format!("已切换到 agent「{name}」"));
            Task::none()
        }
        Message::CloudToken(text) => {
            state.cloud.token = text;
            Task::none()
        }
        Message::CloudToggleToken => {
            state.cloud.show_token = !state.cloud.show_token;
            Task::none()
        }
        Message::CloudAccountId(text) => {
            state.cloud.account_id = text;
            Task::none()
        }
        Message::CloudWorkerName(text) => {
            state.cloud.worker_name = text;
            Task::none()
        }
        Message::CloudBundle(text) => {
            state.cloud.bundle = text;
            Task::none()
        }
        Message::CloudApiBase(text) => {
            state.cloud.api_base = text;
            Task::none()
        }
        Message::CloudToggleAdvanced => {
            state.cloud.advanced = !state.cloud.advanced;
            Task::none()
        }
        Message::CloudOpenTokenPage => {
            let url = "https://dash.cloudflare.com/profile/api-tokens";
            match std::process::Command::new("xdg-open").arg(url).spawn() {
                Ok(_) => state.cloud.note = format!("已在浏览器打开：{url}"),
                Err(e) => state.cloud.note = format!("打开浏览器失败（{e}）：{url}"),
            }
            Task::none()
        }
        Message::CloudOpenDashboard => {
            let url = "https://dash.cloudflare.com";
            match std::process::Command::new("xdg-open").arg(url).spawn() {
                Ok(_) => state.cloud.note = format!("已在浏览器打开：{url}"),
                Err(e) => state.cloud.note = format!("打开浏览器失败（{e}）：{url}"),
            }
            Task::none()
        }
        Message::OpenKeymap => {
            let path = KeyMap::path();
            if !path.exists() {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&path, "# 动作=按键（每行一条）\n");
            }
            match std::process::Command::new("xdg-open").arg(&path).spawn() {
                Ok(_) => state.notice = Some(format!("已打开 keymap：{}", path.display())),
                Err(e) => {
                    state.notice = Some(format!(
                        "打开编辑器失败（{e}）；文件路径：{}",
                        path.display()
                    ))
                }
            }
            Task::none()
        }
        Message::CloudDestroyRequest => {
            if state.cloud.token.trim().is_empty() {
                state.cloud.note = "销毁 Worker 也需要 API Token（不会保存）".into();
                return Task::none();
            }
            state.cloud.destroy_confirm = true;
            state.cloud.note = "二次确认：销毁会删除 Cloudflare 上的 Worker，不可恢复".into();
            Task::none()
        }
        Message::CloudDestroyConfirm => {
            state.cloud.busy = true;
            state.cloud.destroy_confirm = false;
            state.cloud.note = "正在销毁 Cloudflare Worker…".into();
            destroy_task(cloud_request(&state.cloud))
        }
        Message::CloudDestroyCancel => {
            state.cloud.destroy_confirm = false;
            state.cloud.note.clear();
            Task::none()
        }
        Message::CloudJoinUrl(text) => {
            state.cloud.join_url = text;
            Task::none()
        }
        Message::CloudRefresh(snapshot) => {
            state.cloud.snapshot = snapshot;
            state.cloud.busy = false;
            state.cloud.last_poll = Some(Instant::now());
            Task::none()
        }
        Message::CloudDeploy => {
            if state.cloud.token.trim().is_empty() {
                state.cloud.note = "先粘贴 Cloudflare API Token（不会保存）".into();
                return Task::none();
            }
            let bundle = state.cloud.bundle.trim();
            if !bundle.is_empty() && !std::path::Path::new(bundle).exists() {
                state.cloud.note = format!("Worker 包目录不存在：{bundle}");
                return Task::none();
            }
            state.cloud.busy = true;
            state.cloud.destroy_confirm = false;
            state.cloud.note = "正在部署：上传脚本 → 写入 SETUP_TOKEN → 启用子域…".into();
            deploy_task(cloud_request(&state.cloud))
        }
        Message::CloudJoin => {
            let url = state.cloud.join_url.trim().to_owned();
            if url.is_empty() {
                state.cloud.note = "填已有 coordinator 的地址".into();
                return Task::none();
            }
            let settings = CoordinatorSettings {
                url,
                pool_id: String::new(),
                node_name: if state.cloud.snapshot.node.is_empty() {
                    "local".into()
                } else {
                    state.cloud.snapshot.node.clone()
                },
            };
            match jita_core::config::save_coordinator(
                &jita_core::config::coordinator_config_path(),
                &settings,
            ) {
                Ok(()) => state.cloud.note = "已保存地址；用 jita cloud status 确认接入，配对码需在老节点批准".into(),
                Err(e) => state.cloud.note = format!("保存失败：{e}"),
            }
            refresh_cloud()
        }
        Message::CloudTest => {
            state.cloud.note = "正在测试连接…".into();
            state.cloud.busy = true;
            refresh_cloud()
        }
        Message::CloudDisconnect => {
            // 走 jita cloud disconnect：先把 coordinator epoch 导回本地仲裁
            // （取较大值），再删配置；不可达时会拒绝，避免 epoch 倒退。
            state.cloud.note = "正在退回单机（先导回 epoch）…".into();
            state.cloud.busy = true;
            disconnect_task()
        }
        Message::CloudActionDone(text) => {
            state.cloud.note = text.trim().to_owned();
            state.cloud.token.clear(); // Token 用完即清
            state.cloud.destroy_confirm = false;
            state.cloud.busy = false;
            refresh_cloud()
        }
        Message::WindowCloseRequested(id) => {
            // 关闭窗口 = 隐藏到托盘；真正退出走托盘菜单「退出」
            iced::window::set_mode(id, iced::window::Mode::Hidden)
        }
        Message::DecidePermission {
            session_id,
            intent_key,
            action,
            resources,
            approve,
        } => decide_one(state, &session_id, &intent_key, action, resources, approve),
        Message::Approve => decide(state, true),
        Message::Reject => decide(state, false),
        Message::Noop => Task::none(),
    }
}

/// 停止走执行器 `StopTurn`：先 SIGINT，15 秒不退才强杀。
/// 宽限窗口放在后台线程里等，界面立刻显示「正在停止」，不冻结渲染。
fn stop_turn(state: &mut State) -> Task<Message> {
    let Some(session) = state.selected.clone() else {
        state.notice = Some("先选择一个会话".into());
        return Task::none();
    };
    if state.stopping_sessions.contains(&session) {
        state.notice = Some("正在停止（当前步骤完成后停）".into());
        return Task::none();
    }
    state.stopping_sessions.insert(session.clone());
    state.notice = Some("正在停止（当前步骤完成后停）".into());
    let node = state.node.clone();
    Task::perform(
        async move {
            let target = session.clone();
            match tokio::task::spawn_blocking(move || node.stop_session(&target)).await {
                Ok(result) => (session, result.map_err(|e| e.to_string())),
                Err(e) => (session, Err(format!("停止任务未能执行：{e}"))),
            }
        },
        |(session_id, result)| Message::StopDone { session_id, result },
    )
}

fn select_session(state: &mut State, session: String) -> Task<Message> {
    if state.selected.as_deref() != Some(session.as_str()) {
        state.selected = Some(session.clone());
        // 每个会话的未发送文字按会话恢复；输入时已实时写盘。
        state.draft = load_draft(&state.node.dir, &session);
        state.slash_hint = false;
        state.mentions.clear();
        state.draft_error_notified = false;
    }
    state.refresh();
    Task::none()
}

/// 批准/拒绝只走执行器 `Decide`：规则持久化、日志记录与幂等都在那里。
/// 优先处理当前会话；当前会话没有可批准项时，落到全局第一项并切过去。
fn decide(state: &mut State, approve: bool) -> Task<Message> {
    let selected = state.selected.clone();
    let mut target = None;
    if let Some(session) = selected.as_deref() {
        target = state
            .pending
            .iter()
            .find(|p| {
                p.session_id == session
                    && p.kind == PendingKind::Permission
                    && p.intent_key.is_some()
            })
            .cloned();
        if target.is_none() && state.pending.iter().any(|p| p.session_id == session) {
            state.notice =
                Some("当前会话只有需要人工查看的项；时间线里没有可批准的权限请求".into());
            return Task::none();
        }
    }
    if target.is_none() {
        target = state
            .pending
            .iter()
            .find(|p| p.kind == PendingKind::Permission && p.intent_key.is_some())
            .cloned();
    }
    let Some(target) = target else {
        state.notice = Some("当前没有待批准的外部操作".into());
        return Task::none();
    };
    let session = target.session_id.clone();
    if state.selected.as_deref() != Some(session.as_str()) {
        state.selected = Some(session.clone());
        state.draft = load_draft(&state.node.dir, &session);
        state.slash_hint = false;
        state.mentions.clear();
    }
    let key = target.intent_key.clone().unwrap_or_default();
    decide_one(
        state,
        &session,
        &key,
        target.action.clone(),
        target.resources.clone(),
        approve,
    )
}

/// 精确决定一条权限请求。`Decide` 若因回合仍在运行返回 Invalid，
/// 必须把原因显示成一行说明，不能静默吞掉。
fn decide_one(
    state: &mut State,
    session: &str,
    key: &str,
    action: String,
    resources: Vec<String>,
    approve: bool,
) -> Task<Message> {
    if state.selected.as_deref() != Some(session) {
        state.selected = Some(session.to_owned());
        state.draft = load_draft(&state.node.dir, session);
        state.slash_hint = false;
        state.mentions.clear();
        state.draft_error_notified = false;
    }
    let resource_label = if resources.is_empty() {
        "*".to_owned()
    } else {
        resources.join(",")
    };
    let decision = if approve {
        Decision::Approve
    } else {
        Decision::Reject
    };
    match state.node.decide(session, key, decision) {
        Ok(_) => {
            state.notice = Some(format!(
                "{} {} {resources}",
                if approve { "已批准" } else { "已拒绝" },
                action,
                resources = resource_label,
            ))
        }
        Err(error) => {
            let error = error.to_string();
            state.notice = Some(if error.contains("回合") || error.contains("正在停止") {
                format!(
                    "未{}：{error} · 等当前这一步结束后再试",
                    if approve { "批准" } else { "拒绝" }
                )
            } else {
                format!(
                    "{}失败：{error}",
                    if approve { "批准" } else { "拒绝" }
                )
            });
        }
    }
    state.refresh();
    Task::none()
}

/// 草稿和会话日志放在同一个节点目录，按会话 id 一一对应。
fn draft_path(dir: &std::path::Path, session: &str) -> PathBuf {
    dir.join(format!("{session}.draft"))
}

fn load_draft(dir: &std::path::Path, session: &str) -> String {
    std::fs::read_to_string(draft_path(dir, session)).unwrap_or_default()
}

/// 空文本表示没有草稿：删文件，避免重启后恢复一条已发送的内容。
fn save_draft_file(dir: &std::path::Path, session: &str, text: &str) -> io::Result<()> {
    let path = draft_path(dir, session);
    if text.is_empty() {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        };
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("draft.tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, &path)
}

fn save_current_draft(state: &mut State) {
    let Some(session) = state.selected.clone() else {
        return;
    };
    let dir = state.node.dir.clone();
    let text = state.draft.clone();
    match save_draft_file(&dir, &session, &text) {
        Ok(()) => state.draft_error_notified = false,
        Err(e) if !state.draft_error_notified => {
            state.notice = Some(format!("草稿保存失败：{e}"));
            state.draft_error_notified = true;
        }
        Err(_) => {}
    }
}

fn clear_draft(state: &mut State) {
    state.draft.clear();
    state.slash_hint = false;
    state.mentions.clear();
    if let Some(session) = state.selected.clone() {
        let dir = state.node.dir.clone();
        if let Err(e) = save_draft_file(&dir, &session, "") {
            state.notice = Some(format!("删除草稿失败：{e}"));
        }
    }
    state.draft_error_notified = false;
}

/// 走子进程跑 `jita cloud status`，复用同一份部署/状态代码且不阻塞渲染线程。
fn refresh_cloud() -> Task<Message> {
    Task::perform(
        async {
            tokio::task::spawn_blocking(crate::cloud::cli::status_json)
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")))
                .unwrap_or_else(|e| serde_json::json!({"mode": "error", "note": e.to_string()}))
        },
        |v| Message::CloudRefresh(CloudSnapshot::from_value(&v)),
    )
}

/// 「部署」/「销毁」共用的子进程配置。Token 只走环境变量，**不出现在命令行参数**。
struct CloudRequest {
    token: String,
    account_id: String,
    worker_name: String,
    bundle: String,
    api_base: String,
}

fn cloud_request(cloud: &CloudUi) -> CloudRequest {
    CloudRequest {
        token: cloud.token.clone(),
        account_id: cloud.account_id.trim().to_owned(),
        worker_name: cloud.worker_name.trim().to_owned(),
        bundle: cloud.bundle.trim().to_owned(),
        api_base: cloud.api_base.trim().to_owned(),
    }
}

/// 把非空配置项拼到命令行；Token 始终只走环境变量。
fn cloud_command(action: &[&str], req: &CloudRequest, with_bundle: bool) -> std::process::Command {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap_or_default());
    cmd.args(action).env("JITA_CF_API_TOKEN", &req.token);
    if !req.account_id.is_empty() {
        cmd.args(["--account-id", &req.account_id]);
    }
    if !req.worker_name.is_empty() {
        cmd.args(["--worker-name", &req.worker_name]);
    }
    if !req.api_base.is_empty() {
        cmd.args(["--api-base", &req.api_base]);
    }
    if with_bundle && !req.bundle.is_empty() {
        cmd.args(["--bundle", &req.bundle]);
    }
    cmd
}

fn run_cloud(action: &'static [&'static str], req: CloudRequest, with_bundle: bool) -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
                let out = cloud_command(action, &req, with_bundle).output()?;
                Ok(format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                ))
            })
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")))
            .unwrap_or_else(|e| e.to_string())
        },
        Message::CloudActionDone,
    )
}

fn deploy_task(req: CloudRequest) -> Task<Message> {
    run_cloud(&["cloud", "deploy"], req, true)
}

fn destroy_task(req: CloudRequest) -> Task<Message> {
    run_cloud(&["cloud", "destroy", "--yes"], req, false)
}

fn disconnect_task() -> Task<Message> {
    Task::perform(
        async {
            tokio::task::spawn_blocking(|| -> anyhow::Result<String> {
                let exe = std::env::current_exe()?;
                let out = std::process::Command::new(exe)
                    .args(["cloud", "disconnect"])
                    .output()?;
                Ok(format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                ))
            })
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")))
            .unwrap_or_else(|e| e.to_string())
        },
        Message::CloudActionDone,
    )
}

fn show_window() -> Task<Message> {
    iced::window::oldest().then(|id| match id {
        Some(id) => Task::batch([
            iced::window::set_mode(id, iced::window::Mode::Windowed),
            iced::window::minimize(id, false),
        ]),
        None => Task::none(),
    })
}

/// 按住 Ctrl（无 Alt，避开 AltGr）时输入框只多出一个标点：这是 Ctrl+符号 快捷键
/// 被输入框当成文字插入的回声，应丢弃。粘贴（Ctrl+V）、Ctrl+退格等不受影响。
fn shortcut_echo(state: &State, text: &str) -> bool {
    if !state.modifiers.command() || state.modifiers.alt() {
        return false;
    }
    if text.chars().count() != state.draft.chars().count() + 1 {
        return false;
    }
    let mut old = state.draft.chars().peekable();
    let mut inserted = None;
    for c in text.chars() {
        if inserted.is_none() && old.peek() != Some(&c) {
            inserted = Some(c);
            continue;
        }
        if old.next() != Some(c) {
            return false;
        }
    }
    inserted.is_some_and(|c| c.is_ascii_punctuation())
}

fn handle_event(state: &mut State, event: iced::Event) -> Task<Message> {
    if let iced::Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = &event {
        state.modifiers = *modifiers;
        return Task::none();
    }
    let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event else {
        return Task::none();
    };
    let Some(shortcut) = Shortcut::from_iced(&key, modifiers) else {
        return Task::none();
    };
    let Some(binding) = state.keys.resolve(&shortcut) else {
        return Task::none();
    };
    let action = binding.action.clone();
    let digit = shortcut
        .key
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=9).contains(n));
    run_action(state, &action, digit)
}

/// keymap 里的 action → 现有 Message/状态逻辑。
fn run_action(state: &mut State, action: &str, digit: Option<usize>) -> Task<Message> {
    match action {
        "settings.open" => {
            state.overlay = if state.overlay == Overlay::Settings {
                Overlay::None
            } else {
                state.settings.status.clear();
                Overlay::Settings
            };
            Task::none()
        }
        "settings.multi_node" => update(state, Message::OpenMultiNode),
        "settings.close" => {
            if state.overlay != Overlay::None {
                state.overlay = Overlay::None;
            } else if state.new_session_open {
                state.new_session_open = false;
            } else {
                // 走消息路径，确保本机草稿文件一起删除。
                return update(state, Message::ClearDraft);
            }
            Task::none()
        }
        "agent.select" => update(state, Message::OpenAgentSelect),
        "session.new" => update(state, Message::OpenNewSession),
        "session.stop" => update(state, Message::StopTurn),
        "session.approve" => update(state, Message::Approve),
        "session.reject" => update(state, Message::Reject),
        "inspector.toggle" => update(state, Message::ToggleInspector),
        "completion.tab" => {
            if state.overlay != Overlay::None {
                return Task::none();
            }
            if let Some(m) = state.mentions.first().cloned() {
                return update(state, Message::PickMention(m));
            }
            let ids: Vec<String> = state
                .agent_registry
                .selectable()
                .into_iter()
                .map(|a| a.id.clone())
                .collect();
            if !ids.is_empty() {
                let next = ids
                    .iter()
                    .position(|x| *x == state.agent_id)
                    .map(|i| ids[(i + 1) % ids.len()].clone())
                    .unwrap_or_else(|| ids[0].clone());
                return update(state, Message::SelectAgent(next));
            }
            Task::none()
        }
        "session.select_digit" => {
            let Some(n) = digit else {
                return Task::none();
            };
            if let Some(s) = state.sessions.get(n.saturating_sub(1)) {
                return update(state, Message::SelectSession(s.session_id.clone()));
            }
            Task::none()
        }
        other => {
            state.notice = Some(format!("未知快捷键动作：{other}"));
            Task::none()
        }
    }
}

/// 文档 15 阶段 F：composer 输入 `@xxx` 时列出可提及的 agent / skill。
/// hidden 的主 agent 不进补全（对齐 opencode），候选按前缀过滤。
fn mention_candidates(state: &State, draft: &str) -> Vec<String> {
    let Some(at) = draft.rfind('@') else {
        return Vec::new();
    };
    let tail = &draft[at + 1..];
    if tail.is_empty()
        || !tail
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Vec::new();
    }
    let project = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut names: Vec<String> = state
        .agent_registry
        .all()
        .iter()
        .filter(|a| !a.hidden && a.mode != jita_agent::definition::AgentMode::Primary)
        .map(|a| format!("@{}", a.id))
        .collect();
    for s in
        jita_agent::skill::discover(&jita_agent::default_roots(&project)).unwrap_or_default()
    {
        names.push(format!("@{}", s.id));
    }
    let needle = format!("@{tail}").to_lowercase();
    names.retain(|n| n.to_lowercase().starts_with(&needle));
    names.sort();
    names.dedup();
    names.truncate(6);
    names
}

fn submit(state: &mut State) -> Task<Message> {
    let mut task = state.draft.trim().to_owned();
    if task.is_empty() {
        return Task::none();
    }
    // 文档 15 阶段 Q：命令级 agent/model 覆盖（对齐 opencode switchAgent/switchModel）。
    let mut command_agent: Option<String> = None;
    let mut command_model: Option<String> = None;
    let project = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // 文档 15 阶段 H：config.toml 的内联命令 / 命名引用源
    let agent_config = jita_agent::config::AgentConfig::load(&project);
    // `/` 命令：内置动作 + 文件命令 + config 内联命令（内联优先）
    if let Some(rest) = task.strip_prefix('/') {
        let mut parts = rest.splitn(2, char::is_whitespace);
        let name = parts.next().unwrap_or("").trim().to_owned();
        let arguments = parts.next().unwrap_or("").trim().to_owned();
        clear_draft(state);
        match name.as_str() {
            "new" | "n" => return update(state, Message::OpenNewSession),
            "stop" | "s" => return update(state, Message::StopTurn),
            "settings" | "config" => return update(state, Message::OpenSettings),
            _ => {
                let roots = jita_agent::default_roots(&project);
                let mut commands = jita_agent::command::discover(&roots).unwrap_or_default();
                // 文档 15 阶段 H：config.toml 的内联命令覆盖同名文件命令
                for c in agent_config.inline_commands() {
                    commands.retain(|x| x.name != c.name);
                    commands.push(c);
                }
                match commands.iter().find(|c| c.name == name) {
                    Some(cmd) => {
                        // 文档 15 阶段 Q：命令级 switchAgent / switchModel + config.shell
                        command_agent = cmd.agent.clone();
                        command_model = cmd.model.clone();
                        let rendered = jita_agent::command::render_with_shell(
                            cmd, &arguments, &project, agent_config.shell.as_deref(),
                        );
                        match rendered {
                            Ok(rendered) => task = rendered,
                            Err(e) => {
                                state.notice = Some(format!("命令 /{name} 渲染失败：{e}"));
                                return Task::none();
                            }
                        }
                    }
                    None => {
                        state.notice = Some(format!("未知命令 /{name}"));
                        return Task::none();
                    }
                }
            }
        }
    }
    // `@agent` 提及（文档 15）：把当前任务路由到指定的子 agent
    if let Some(agent) = state.agent_registry.mentioned(&task) {
        let id = agent.id.clone();
        let name = agent.name.clone();
        state.agent_id = id;
        state.notice = Some(format!("本轮由子 agent「{name}」处理"));
    }
    // `@file` / `@dir` / `@agent` / `@skill` / `@<命名源>` 展开（文档 15 阶段 H）
    let no_skills: Vec<jita_agent::tools::SkillInfo> = Vec::new();
    let sources = agent_config.reference_sources(&project);
    if let Ok(expanded) = jita_agent::reference::expand_with_sources(
        &task,
        &project,
        &state.agent_registry,
        &no_skills,
        &sources,
    ) {
        task = expanded;
    }
    if state.selected.is_none() {
        state.notice = Some(format!("先按 {} 新建一个会话", state.keys.label("session.new")));
        return Task::none();
    }
    let session = state.selected.clone().unwrap();
    let provider = state.configured();
    // 文档 15 阶段 Q：命令级 agent 覆盖优先于 @ 提及（opencode switchAgent）。
    if let Some(a) = &command_agent {
        if state.agent_registry.get(a).is_some() {
            state.agent_id = a.clone();
        }
    }
    let agent_id = state.agent_id.clone();
    match state.node.start(
        &session,
        6,
        provider,
        &task,
        &agent_id,
        command_model.as_deref(),
    ) {
        Ok(()) => {
            clear_draft(state);
            state.notice = Some(if provider {
                "任务已下发 · 真实模型".into()
            } else {
                "任务已下发 · 脚本模式（未配置模型）".into()
            });
            // 立刻给一次刷新，让用户消息尽快出现
            state.refresh();
            // 发送后把焦点留在输入框，可以继续用键盘操作。
            return iced::widget::operation::focus("composer");
        }
        Err(e) => {
            let reason = e.to_string();
            // 执行器不排队：回合仍在跑时直接拒绝。把 Invalid 变成一行说明，
            // 不吞掉，也不让界面假装消息已发出。
            state.notice = Some(if reason.contains("回合") || reason.contains("正在停止") {
                format!("未发送：{reason} · 等当前这一步结束后再试")
            } else {
                format!("未发送：{reason}")
            });
        }
    }
    Task::none()
}

fn create_session(state: &mut State) -> Task<Message> {
    let title = state.new_title.trim().to_owned();
    if title.is_empty() {
        state.notice = Some("给会话起个名字".into());
        return Task::none();
    }
    let workspace = if state.new_workspace.trim().is_empty() {
        default_workspace(&title)
    } else {
        PathBuf::from(state.new_workspace.trim())
    };
    match state
        .node
        .create_session(&title, &workspace, Some(&state.agent_id))
    {
        Ok(session) => {
            state.selected = Some(session.session_id);
            state.overlay = Overlay::None;
            state.new_session_open = false;
            clear_draft(state);
            state.notice = Some(format!("已新建「{title}」· 在下方输入任务并回车"));
            state.refresh();
            // 基线：创建成功后焦点直接进入 composer，不用再点鼠标。
            return iced::widget::operation::focus("composer");
        }
        Err(e) => state.notice = Some(format!("新建会话失败：{e}")),
    }
    Task::none()
}

fn slug(title: &str, n: usize) -> String {
    let ascii: String = title
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(24)
        .collect();
    if ascii.is_empty() {
        format!("s{}", n + 1)
    } else {
        format!("{}-{}", ascii.to_ascii_lowercase(), n + 1)
    }
}

fn default_workspace(title: &str) -> PathBuf {
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("jita").join("ws").join(slug(title, 0))
}
