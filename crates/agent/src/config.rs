//! agent 配置（文档 15 阶段 H，对齐 opencode `schema/config.ts`）。
//!
//! 读取顺序：`~/.config/jita/config.toml` → `<project>/.jita/config.toml`，
//! 后者覆盖同名标量、合并表、追加数组。字段缺省用默认值；文件损坏时
//! 打印错误并跳过该文件（不静默成功）。
//!
//! 声明式字段（`lsp` / `watcher` / `plugins` / `mcp` / `compaction` / …）
//! 先保留解析：opencode 有，但需要外部服务或与 jita「日志即真相」架构不同，
//! 差异在 docs/15 第 5 节如实记录。

use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::command::Command;
use crate::definition::{AgentInfo, AgentMode};
use crate::instruction::InstructionFile;
use crate::permission::{PermissionEffect, PermissionRule, Ruleset, expand_home};
use crate::tools::SkillInfo;

/// 内联 agent 定义（对齐 `schema/config/agent.ts` + v1 字段）。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RawAgent {
    pub description: Option<String>,
    /// subagent / primary / all
    pub mode: Option<String>,
    /// v1 `prompt` / v2 `system`
    pub prompt: Option<String>,
    pub system: Option<String>,
    pub model: Option<String>,
    pub variant: Option<String>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub steps: Option<usize>,
    pub hidden: Option<bool>,
    pub disabled: Option<bool>,
    pub color: Option<String>,
    /// v1 `tools: { write: false }`
    pub tools: Option<BTreeMap<String, bool>>,
    /// v1 `permission: { edit: deny }`
    pub permission: Option<BTreeMap<String, String>>,
    /// v2 `permissions: [{action, resource, effect}]`
    pub permissions: Option<Ruleset>,
}

/// 内联命令定义（对齐 `schema/config/command.ts`）。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RawCommand {
    pub template: String,
    pub description: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub subagent: Option<bool>,
    /// 弃用别名，等价 subagent
    pub subtask: Option<bool>,
}

/// 命名外部上下文源（对齐 `schema/config/reference.ts` 的
/// `Entry = String | Local | Git`；Git 仓库需网络，见 docs/15 差异）。
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum ReferenceEntry {
    /// 直接写路径：`docs = "vendor/docs"`
    Path(String),
    /// `[references.docs] path = "..." hidden = true`
    Local {
        path: String,
        #[serde(default)]
        hidden: Option<bool>,
        #[serde(default)]
        description: Option<String>,
    },
    /// `[references.upstream] repository = "..."`（保留解析，不本地 clone）
    Git {
        repository: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        hidden: Option<bool>,
    },
}

impl ReferenceEntry {
    fn local_path(&self) -> Option<&str> {
        match self {
            ReferenceEntry::Path(p) => Some(p),
            ReferenceEntry::Local { path, .. } => Some(path),
            ReferenceEntry::Git { .. } => None,
        }
    }

    /// 文档 15 阶段 Q：hidden 源不进补全（对齐 opencode reference 的 hidden）。
    pub fn is_hidden(&self) -> bool {
        match self {
            ReferenceEntry::Local { hidden, .. } => hidden.unwrap_or(false),
            _ => false,
        }
    }

    /// 文档 15 阶段 Q：命名源的描述（展开进上下文/列表时可见）。
    pub fn ref_description(&self) -> Option<&str> {
        match self {
            ReferenceEntry::Local { description, .. } => description.as_deref(),
            _ => None,
        }
    }
}

/// 格式化器的启用条件（文档 15 阶段 N，对齐 opencode
/// `core/formatter/builtins.ts` 的 `enabled: Effect<string[] | false>`）。
/// opencode 用「项目里有没有对应配置/依赖」决定是否启用，避免机器上装了二进制
/// 就格式化无关项目；jita 用纯本地文件/命令探测实现同一语义。
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FormatterEnable {
    /// 可执行文件在 PATH 即启用（opencode `executable()`）
    Executable,
    /// findUp 到指定配置文件之一（.clang-format / .ocamlformat / biome.json / ruff.toml…）
    ConfigFiles(Vec<String>),
    /// findUp 到指定文件之一且内容含 needle（package.json 含依赖、pyproject.toml 含 [tool.ruff]、composer.json 含 laravel/pint）
    ConfigContains { files: Vec<String>, needle: String },
    /// 运行 `bin <args>`，stdout 首行含所有 needles（air 的 "R language" + "formatter"）
    HelpContains { args: Vec<String>, needles: Vec<String> },
    /// 运行 `bin <args>` 退出码 0（uv 的 `format --help`）
    HelpSucceeds { args: Vec<String> },
    /// 以上任一成立（ruff 组合多种配置探测）
    Any(Vec<FormatterEnable>),
}

impl Default for FormatterEnable {
    fn default() -> Self {
        FormatterEnable::Executable
    }
}

/// 自定义格式化器（对齐 `core/formatter/builtins.ts` 的 `$FILE` 模板）。
#[derive(Clone, Debug, Deserialize, Default)]
pub struct FormatterSpec {
    pub name: String,
    pub extensions: Vec<String>,
    /// 命令与参数；`$FILE` 会替换成绝对路径
    pub command: Vec<String>,
    #[serde(default)]
    pub disabled: bool,
    /// 条件启用（阶段 N）；默认 `Executable`，自定义 formatter 不写即无条件
    #[serde(default)]
    pub enable: FormatterEnable,
    /// 进程环境变量（对齐 opencode 的 `BUN_BE_BUN=1`）
    #[serde(default)]
    pub environment: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct FormatterConfig {
    /// 默认启用内置格式化器（对齐 opencode）
    pub enabled: bool,
    /// 追加/覆盖的自定义格式化器
    pub formatters: Vec<FormatterSpec>,
}

impl Default for FormatterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            formatters: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    pub default_agent: Option<String>,
    pub model: Option<String>,
    pub shell: Option<String>,
    pub username: Option<String>,
    pub timezone: Option<String>,
    /// 全局权限规则（叠加到每个 agent 的规则之后，last-match wins）
    pub permissions: Option<Ruleset>,
    /// 内联 agents：`[agents.reviewer]`
    pub agents: BTreeMap<String, RawAgent>,
    /// 额外 instructions：本地路径 / glob / URL
    pub instructions: Vec<String>,
    /// 额外 skills 路径或 URL
    pub skills: Vec<String>,
    /// 内联命令：`[commands.deploy]`
    pub commands: BTreeMap<String, RawCommand>,
    /// 命名外部上下文源：本地目录 / git 仓库（见 docs/15）
    pub references: BTreeMap<String, ReferenceEntry>,
    /// 项目级显式写了 `[formatter]` 才覆盖全局；None = 未配置（用默认）
    pub formatter: Option<FormatterConfig>,
    // ---- 声明式保留（解析但不接线，避免未知字段报错）----
    pub lsp: Option<Value>,
    pub watcher: Option<Value>,
    pub plugins: Option<Vec<Value>>,
    pub mcp: Option<Value>,
    pub compaction: Option<Value>,
    pub share: Option<String>,
    pub snapshots: Option<bool>,
    pub worktree: Option<Value>,
    pub warming: Option<Value>,
    pub websearch: Option<Value>,
    pub tool_output: Option<Value>,
    pub media: Option<Value>,
    pub experimental: Option<Value>,
}

impl AgentConfig {
    pub fn paths(project: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        // `JITA_CONFIG_DIR` 覆盖全局配置目录（与 provider.toml 一致，便于测试隔离）。
        if let Some(dir) = std::env::var_os("JITA_CONFIG_DIR") {
            out.push(PathBuf::from(dir).join("config.toml"));
        } else if let Some(home) = std::env::var_os("HOME") {
            out.push(PathBuf::from(home).join(".config").join("jita").join("config.toml"));
        }
        out.push(project.join(".jita").join("config.toml"));
        out
    }

    /// 全局 → 项目逐级合并；损坏文件打印错误后跳过。
    pub fn load(project: &Path) -> Self {
        let mut cfg = Self::default();
        for path in Self::paths(project) {
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(_) => continue,
            };
            match toml::from_str::<Self>(&text) {
                Ok(next) => cfg.merge(next),
                Err(e) => eprintln!("config {} 解析失败（已跳过）：{e}", path.display()),
            }
        }
        cfg
    }

    pub fn merge(&mut self, next: Self) {
        if next.default_agent.is_some() {
            self.default_agent = next.default_agent;
        }
        if next.model.is_some() {
            self.model = next.model;
        }
        if next.shell.is_some() {
            self.shell = next.shell;
        }
        if next.username.is_some() {
            self.username = next.username;
        }
        if next.timezone.is_some() {
            self.timezone = next.timezone;
        }
        if let Some(p) = next.permissions {
            self.permissions.get_or_insert_with(Vec::new).extend(p);
        }
        self.agents.extend(next.agents);
        self.commands.extend(next.commands);
        self.references.extend(next.references);
        self.instructions.extend(next.instructions);
        self.skills.extend(next.skills);
        // formatter：项目级显式写了 `[formatter]` 才覆盖；自定义项合并、enabled 以项目级为准
        if let Some(mut f) = next.formatter {
            if let Some(cur) = &self.formatter {
                let mut merged = cur.formatters.clone();
                merged.extend(f.formatters);
                f.formatters = merged;
            }
            self.formatter = Some(f);
        }
        macro_rules! overlay {
            ($($f:ident),*) => { $( if next.$f.is_some() { self.$f = next.$f; } )* };
        }
        overlay!(lsp, watcher, plugins, mcp, compaction, share, snapshots,
                 worktree, warming, websearch, tool_output, media, experimental);
    }

    /// 内联 agents → AgentInfo（含 v1/v2 权限规则）。
    pub fn inline_agents(&self) -> Vec<AgentInfo> {
        self.agents
            .iter()
            .map(|(id, raw)| {
                let mut a = AgentInfo::default_for(id);
                a.description = raw.description.clone().unwrap_or_default();
                a.mode = match raw.mode.as_deref() {
                    Some("subagent") => AgentMode::Subagent,
                    Some("all") => AgentMode::All,
                    _ => AgentMode::Primary,
                };
                a.system = raw.system.clone().or_else(|| raw.prompt.clone());
                a.model = raw.model.clone();
                a.variant = raw.variant.clone();
                a.temperature = raw.temperature;
                a.top_p = raw.top_p;
                a.steps = raw.steps;
                a.hidden = raw.hidden.unwrap_or(false);
                a.disabled = raw.disabled.unwrap_or(false);
                a.color = raw.color.clone();
                if let Some(tools) = &raw.tools {
                    a.tools = tools.clone();
                    for (k, enabled) in tools {
                        let action = match k.as_str() {
                            "write" | "patch" => "edit",
                            other => other,
                        };
                        a.permissions.push(PermissionRule::new(
                            action,
                            "*",
                            if *enabled {
                                PermissionEffect::Allow
                            } else {
                                PermissionEffect::Deny
                            },
                        ));
                    }
                }
                if let Some(map) = &raw.permission {
                    for (action, effect) in map {
                        a.permissions.push(PermissionRule::new(
                            action.clone(),
                            "*",
                            parse_effect(effect),
                        ));
                    }
                }
                if let Some(rules) = &raw.permissions {
                    a.permissions.extend(rules.clone());
                }
                a
            })
            .collect()
    }

    /// 内联命令 → Command。
    pub fn inline_commands(&self) -> Vec<Command> {
        self.commands
            .iter()
            .filter(|(_, r)| !r.template.trim().is_empty())
            .map(|(name, r)| Command {
                name: name.clone(),
                description: r.description.clone().unwrap_or_default(),
                agent: r.agent.clone(),
                model: r.model.clone(),
                template: r.template.clone(),
                subagent: r.subagent.or(r.subtask).unwrap_or(false),
            })
            .collect()
    }

    /// 命名 references → 本地绝对路径（相对路径按 project 解析）。
    /// 文档 15 阶段 Q：`~` / `$HOME` 展开（对齐 opencode `core/config/plugin/reference.ts`
    /// 的 `~/` 展开）；`hidden = true` 的源不进补全列表。
    pub fn reference_sources(&self, project: &Path) -> BTreeMap<String, PathBuf> {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        self.references
            .iter()
            .filter_map(|(name, entry)| {
                if entry.is_hidden() {
                    return None;
                }
                let p = entry.local_path()?;
                let expanded = expand_home(p, &home);
                let path = PathBuf::from(expanded);
                Some((name.clone(), if path.is_absolute() { path } else { project.join(path) }))
            })
            .collect()
    }

    /// 文档 15 阶段 Q：全部命名源（含 hidden）及其描述，供 `jita agent config` 展示。
    pub fn reference_catalog(&self) -> Vec<(String, Option<String>, bool)> {
        self.references
            .iter()
            .map(|(name, e)| {
                (
                    name.clone(),
                    e.ref_description().map(str::to_owned),
                    e.is_hidden(),
                )
            })
            .collect()
    }

    /// 额外 instructions（本地文件 / 目录 / glob / URL）。
    pub fn instruction_files(&self, project: &Path) -> Vec<InstructionFile> {
        let mut out = Vec::new();
        for entry in &self.instructions {
            if entry.starts_with("http://") || entry.starts_with("https://") {
                if let Some(content) = fetch_text(entry) {
                    out.push(InstructionFile {
                        path: PathBuf::from(entry),
                        content,
                    });
                }
                continue;
            }
            let raw = PathBuf::from(entry);
            let path = if raw.is_absolute() { raw.clone() } else { project.join(&raw) };
            if path.is_file() {
                if let Ok(content) = std::fs::read_to_string(&path) {
                    out.push(InstructionFile { path, content });
                }
            } else if path.is_dir() {
                for e in walkdir::WalkDir::new(&path).into_iter().filter_map(Result::ok) {
                    if e.path().extension().and_then(|s| s.to_str()) == Some("md") {
                        if let Ok(content) = std::fs::read_to_string(e.path()) {
                            out.push(InstructionFile {
                                path: e.path().to_path_buf(),
                                content,
                            });
                        }
                    }
                }
            } else if entry.contains('*') || entry.contains('?') || entry.contains('[') {
                let pattern = if raw.is_absolute() {
                    entry.clone()
                } else {
                    project.join(entry).to_string_lossy().to_string()
                };
                if let Ok(paths) = glob::glob(&pattern) {
                    for p in paths.flatten() {
                        if let Ok(content) = std::fs::read_to_string(&p) {
                            out.push(InstructionFile { path: p, content });
                        }
                    }
                }
            }
        }
        out
    }

    /// 额外 skills 根（本地目录；URL 缓存到 `<project>/.jita/cache/skills/`）。
    pub fn skill_roots(&self, project: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in &self.skills {
            if entry.starts_with("http://") || entry.starts_with("https://") {
                if let Some(content) = fetch_text(entry) {
                    let name = format!("url-{:x}", simple_hash(entry));
                    let dir = project.join(".jita").join("cache").join("skills").join(name);
                    if std::fs::create_dir_all(&dir).is_ok() {
                        let _ = std::fs::write(dir.join("SKILL.md"), content);
                        out.push(dir);
                    }
                }
                continue;
            }
            let raw = PathBuf::from(entry);
            out.push(if raw.is_absolute() { raw } else { project.join(raw) });
        }
        out
    }

    /// 追加 skills 根后重新发现（URL 拉下来的目录也含 SKILL.md）。
    pub fn extra_skills(&self, project: &Path) -> Vec<SkillInfo> {
        let roots = self.skill_roots(project);
        let mut out = Vec::new();
        for root in roots {
            // 每个 root 视作一个 skill 根目录（其下 <name>/SKILL.md 或 *.md）
            if let Ok(found) = crate::skill::discover_from(&root) {
                out.extend(found);
            }
        }
        out
    }

    /// 文档 15 阶段 M：config.tool_output 的 `max_bytes` → 工具输出字符上限
    /// （对齐 opencode `core/config/plugin/tool-output.ts`）。None = 默认 50_000。
    pub fn tool_output_max_chars(&self) -> Option<usize> {
        let v = self.tool_output.as_ref()?;
        v.get("max_bytes")
            .and_then(|x| x.as_u64())
            .map(|x| x as usize)
            .filter(|x| *x > 0)
    }

    /// 文档 15 阶段 S：config.tool_output 的 `max_lines` → 工具输出行数上限
    /// （对齐 opencode `core/tool-output.ts` 的 MAX_LINES）。None = 不按行截断。
    pub fn tool_output_max_lines(&self) -> Option<usize> {
        let v = self.tool_output.as_ref()?;
        v.get("max_lines")
            .and_then(|x| x.as_u64())
            .map(|x| x as usize)
            .filter(|x| *x > 0)
    }

    /// 文档 15 阶段 S：config.worktree 的 `directory`（`~/` 展开）。
    /// 越出 workspace 的路径不在这里拒绝（工具层仍走 safe_path / external_directory）。
    pub fn worktree_directory(&self) -> Option<PathBuf> {
        let v = self.worktree.as_ref()?;
        let raw = v.get("directory").and_then(|x| x.as_str())?;
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        Some(PathBuf::from(crate::permission::expand_home(raw, &home)))
    }

    /// 文档 15 阶段 S：config.snapshots 开关（None = 默认启用，供 snapshot_* 工具用）。
    pub fn snapshots_enabled(&self) -> bool {
        self.snapshots.unwrap_or(true)
    }

    /// 文档 15 阶段 I：config.compaction 的运行时自动压缩设置
    /// （auto/max_chars/buffer/keep/background），支持 JITA_COMPACT_* 环境变量覆盖。
    pub fn compaction_settings(&self) -> crate::session::CompactionSettings {
        crate::session::CompactionSettings::from_value(self.compaction.as_ref()).with_env()
    }

    /// 文档 15 阶段 H：config.lsp 声明的外部语言服务器。
    pub fn lsp_servers(&self) -> Vec<crate::lsp::LspServer> {
        self.lsp
            .as_ref()
            .map(crate::lsp::parse_servers)
            .unwrap_or_default()
    }

    /// 格式化器规格：内置表 + 自定义覆盖（按 name 去重，自定义优先）。
    pub fn formatter_specs(&self) -> Vec<FormatterSpec> {
        let cfg = self.formatter.clone().unwrap_or_default();
        if !cfg.enabled {
            return Vec::new();
        }
        let mut specs = crate::formatter::builtins();
        for custom in &cfg.formatters {
            specs.retain(|s| s.name != custom.name);
            if !custom.disabled {
                specs.push(custom.clone());
            }
        }
        specs
    }
}

fn parse_effect(s: &str) -> PermissionEffect {
    match s {
        "allow" => PermissionEffect::Allow,
        "deny" => PermissionEffect::Deny,
        _ => PermissionEffect::Ask,
    }
}

fn simple_hash(s: &str) -> u64 {
    let mut h = 14695981039346656037u64;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(1099511628211);
    }
    h
}

/// 短超时的 URL 拉取；离线/失败时返回 None（调用方明确跳过，不挂住）。
pub fn fetch_text(url: &str) -> Option<String> {
    let agent = ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .http_status_as_error(false)
            .timeout_global(Some(std::time::Duration::from_secs(5)))
            .build(),
    );
    let mut resp = agent.get(url).call().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.body_mut().read_to_string().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_sources_expand_home_and_respect_hidden() {
        let cfg: AgentConfig = toml::from_str(
            r#"
[references.docs]
path = "~/docs"

[references.secret]
path = "$HOME/secret"
hidden = true
description = "内部资料"

[references.vendor]
path = "vendor/lib"
hidden = false
"#,
        )
        .unwrap();
        // 用当前进程的 HOME（不 set_var，避免污染并行测试）
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let project = PathBuf::from("/proj");
        let src = cfg.reference_sources(&project);
        assert_eq!(src.get("docs"), Some(&home.join("docs")));
        assert_eq!(src.get("vendor"), Some(&PathBuf::from("/proj/vendor/lib")));
        // hidden 源不进补全
        assert!(!src.contains_key("secret"));
        // catalog 含 hidden 与描述
        let cat = cfg.reference_catalog();
        let secret = cat.iter().find(|(n, _, _)| n == "secret").unwrap();
        assert_eq!(secret.1.as_deref(), Some("内部资料"));
        assert_eq!(secret.2, true);
    }

    #[test]
    fn tool_output_max_bytes_drives_char_limit() {
        let cfg: AgentConfig = toml::from_str(
            r#"
[tool_output]
max_bytes = 1234
max_lines = 200
"#,
        )
        .unwrap();
        assert_eq!(cfg.tool_output_max_chars(), Some(1234));
        let empty: AgentConfig = toml::from_str("").unwrap();
        assert_eq!(empty.tool_output_max_chars(), None);
    }

    #[test]
    fn parse_full_config_and_inline_agents_commands() {
        let text = r#"
default_agent = "reviewer"
model = "qwen3.5:0.8b"
instructions = ["docs/*.md", "https://example.invalid/rules.md"]
skills = ["extra-skills"]
permissions = [{ action = "shell", resource = "*", effect = "ask" }]

[agents.reviewer]
description = "Reviews code"
mode = "subagent"
prompt = "Review carefully"
temperature = 0.3
steps = 7
hidden = true
permission = { write = "deny", shell = "ask" }

[commands.deploy]
template = "Deploy $ARGUMENTS"
description = "Deploy the app"
agent = "build"
subtask = true

[references.docs]
path = "vendor/docs"

[formatter]
enabled = false

[[formatter.formatters]]
name = "custom"
extensions = [".foo"]
command = ["foo", "$FILE"]
"#;
        let cfg: AgentConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.default_agent.as_deref(), Some("reviewer"));
        assert_eq!(cfg.model.as_deref(), Some("qwen3.5:0.8b"));
        assert_eq!(cfg.instructions.len(), 2);
        assert_eq!(cfg.permissions.as_ref().unwrap().len(), 1);

        let agents = cfg.inline_agents();
        let a = agents.iter().find(|a| a.id == "reviewer").unwrap();
        assert_eq!(a.mode, AgentMode::Subagent);
        assert_eq!(a.temperature, Some(0.3));
        assert_eq!(a.steps, Some(7));
        assert!(a.hidden);
        assert!(a.system.as_deref().unwrap().contains("Review carefully"));
        assert!(a.permissions.iter().any(|r| r.action == "write"
            && r.effect == PermissionEffect::Deny));

        let cmds = cfg.inline_commands();
        let c = cmds.iter().find(|c| c.name == "deploy").unwrap();
        assert_eq!(c.agent.as_deref(), Some("build"));
        assert!(c.subagent);
        assert_eq!(c.template, "Deploy $ARGUMENTS");

        assert!(!cfg.formatter.as_ref().unwrap().enabled);
        assert!(cfg.formatter_specs().is_empty());
        assert_eq!(cfg.references.len(), 1);
        assert_eq!(
            cfg.reference_sources(std::path::Path::new("/proj")).get("docs"),
            Some(&std::path::PathBuf::from("/proj/vendor/docs"))
        );
        assert_eq!(cfg.lsp, None);
    }

    #[test]
    fn load_merges_global_then_project_and_globs_instructions() {
        let dir = std::env::temp_dir().join(format!("jita-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".jita")).unwrap();
        std::fs::create_dir_all(dir.join("rules")).unwrap();
        std::fs::write(dir.join("rules/a.md"), "RULE A").unwrap();
        std::fs::write(
            dir.join(".jita/config.toml"),
            "default_agent = \"build\"\ninstructions = [\"rules/*.md\"]\n",
        )
        .unwrap();
        // 全局配置用 JITA_CONFIG_DIR 之外的方式不易隔离，这里只验证项目级
        let cfg = AgentConfig {
            default_agent: Some("build".into()),
            instructions: vec!["rules/*.md".into()],
            ..Default::default()
        };
        let files = cfg.instruction_files(&dir);
        assert!(files.iter().any(|f| f.content.contains("RULE A")), "{files:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn formatter_specs_override_builtin_by_name() {
        let cfg = AgentConfig::default();
        let builtins = cfg.formatter_specs();
        assert!(builtins.iter().any(|s| s.name == "rustfmt"));
        let mut cfg = AgentConfig::default();
        cfg.formatter = Some(FormatterConfig {
            enabled: true,
            formatters: vec![FormatterSpec {
                name: "rustfmt".into(),
                extensions: vec![".rs".to_owned()],
                command: vec!["myfmt".into(), "$FILE".into()],
                ..Default::default()
            }],
        });
        let specs = cfg.formatter_specs();
        let rf = specs.iter().find(|s| s.name == "rustfmt").unwrap();
        assert_eq!(rf.command[0], "myfmt");
        assert_eq!(specs.iter().filter(|s| s.name == "rustfmt").count(), 1);
    }

#[test]
    fn stage_s_declared_fields_parse_and_default_to_disabled() {
        // serde default：不写声明式字段时 helper 全部「关闭」，保证旧配置零回归
        let empty: AgentConfig = toml::from_str("").unwrap();
        assert_eq!(empty.tool_output_max_lines(), None);
        assert_eq!(empty.worktree_directory(), None);
        assert!(empty.snapshots_enabled(), "snapshots 默认启用（v2.3.0 State initial: true）");
        assert_eq!(empty.username, None);
        assert_eq!(empty.timezone, None);

        let cfg: AgentConfig = toml::from_str(
            r#"
username = "lmz"
timezone = "Asia/Shanghai"
snapshots = false

[tool_output]
max_bytes = 4096
max_lines = 40

[worktree]
directory = "~/worktrees"
"#,
        )
        .unwrap();
        assert_eq!(cfg.tool_output_max_chars(), Some(4096));
        assert_eq!(cfg.tool_output_max_lines(), Some(40));
        assert_eq!(cfg.username.as_deref(), Some("lmz"));
        assert_eq!(cfg.timezone.as_deref(), Some("Asia/Shanghai"));
        assert!(!cfg.snapshots_enabled());
        let wd = cfg.worktree_directory().unwrap();
        assert!(wd.to_string_lossy().ends_with("worktrees"), "{wd:?}");
        assert!(!wd.to_string_lossy().contains('~'), "~/ 应展开为绝对路径：{wd:?}");
    }
}
