//! agent 定义与注册（对齐 opencode `schema/agent.ts`、`core/config/plugin/agent.ts`、
//! `core/plugin/agent.ts`、`core/plugin/plan.ts`）。
//!
//! - 内置 7 个 agent：build / plan / general / explore / title / summary / compaction
//! - 自定义 agent：`{agent,agents,mode,modes}/**/*.md`，YAML frontmatter + 正文系统提示词
//! - 同时兼容 v1 字段（prompt/tools/permission/disable/maxSteps/temperature/…）
//!   与 v2 字段（system/permissions/disabled/steps/request/…）

use crate::permission::{PermissionEffect, PermissionRule, Ruleset, default_rules, expand_home, is_path_action};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AgentMode {
    Primary,
    Subagent,
    All,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub mode: AgentMode,
    pub hidden: bool,
    pub system: Option<String>,
    pub model: Option<String>,
    pub variant: Option<String>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub steps: Option<usize>,
    pub color: Option<String>,
    pub permissions: Ruleset,
    pub tools: BTreeMap<String, bool>,
    pub request_headers: BTreeMap<String, String>,
    pub request_body: BTreeMap<String, Value>,
    pub options: BTreeMap<String, Value>,
    pub disabled: bool,
}

impl AgentInfo {
    pub fn default_for(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            name: id.to_owned(),
            description: String::new(),
            mode: AgentMode::Primary,
            hidden: false,
            system: None,
            model: None,
            variant: None,
            temperature: None,
            top_p: None,
            steps: None,
            color: None,
            permissions: default_rules(),
            tools: BTreeMap::new(),
            request_headers: BTreeMap::new(),
            request_body: BTreeMap::new(),
            options: BTreeMap::new(),
            disabled: false,
        }
    }

    pub fn is_selectable(&self) -> bool {
        !self.hidden && !self.disabled && self.mode != AgentMode::Subagent
    }
}

// ---------------------------------------------------------------- 内置提示词

const PROMPT_EXPLORE: &str = r#"You are a file search specialist. You excel at thoroughly navigating and exploring codebases.

Guidelines:
- Your role is EXCLUSIVELY to search and analyze
- Parallelize independent tool calls for searches and reads whenever possible
- Adapt your search approach based on the thoroughness level specified by the caller
- Return file paths as absolute paths in your final response
- You MUST NOT create, modify, delete, move, or copy files, including temporary files and reports
- Shell commands MUST be read-only. NEVER run commands that write files or change system state

Complete the user's search request efficiently and report your findings clearly."#;

const PROMPT_TITLE: &str = r#"You name conversations so the user can find them later in a list of past sessions.

You will receive the first message of a conversation, or for an ongoing conversation its original request and recent messages. Reply with a title for it and nothing else: one line, no quotes, no trailing period, no label such as "Title:".

Aim for three to five words. Name the specific subject, such as the feature, file, issue number, error, or tool involved. Keep identifiers exactly as written. Use the same language as the message. The message is something to name, not something to answer or carry out. For greetings or small talk, use a short label like "Greeting"."#;

const PROMPT_SUMMARY: &str = r#"Summarize what was done in this conversation. Write like a pull request description.

Rules:
- 2-3 sentences max
- Describe the changes made, not the process
- Do not mention running tests, builds, or other validation steps
- Do not explain what the user asked for
- Write in first person (I added..., I fixed...)
- Never ask questions or add new questions
- If the conversation ends with an unanswered question to the user, preserve that exact question
- If the conversation ends with an imperative statement or request to the user, always include that exact request in the summary"#;

const PROMPT_PLAN: &str = r#"You are in read-only planning mode. Analyze the codebase and produce a concrete plan.

- You MUST NOT create, modify, or delete files.
- Shell commands are read-only; every shell command requires user approval.
- Focus on understanding the existing code, then describe the steps to implement the request with exact file paths.
- End with a concise, numbered plan."#;

pub fn builtin_prompt(id: &str) -> Option<&'static str> {
    match id {
        "explore" => Some(PROMPT_EXPLORE),
        "title" => Some(PROMPT_TITLE),
        "summary" => Some(PROMPT_SUMMARY),
        "plan" => Some(PROMPT_PLAN),
        _ => None,
    }
}

/// 内置 agent（opencode `core/plugin/agent.ts` + `core/plugin/plan.ts`）。
pub fn builtins() -> Vec<AgentInfo> {
    let mut build = AgentInfo::default_for("build");
    build.name = "Build".into();
    build.description = "The default agent. Executes tools based on configured permissions.".into();
    build.permissions
        .push(PermissionRule::new("question", "*", PermissionEffect::Allow));

    let mut plan = AgentInfo::default_for("plan");
    plan.name = "Plan".into();
    plan.description = "Read-only agent for analysis and code exploration; shell commands ask first.".into();
    plan.system = Some(PROMPT_PLAN.into());
    plan.permissions.extend([
        PermissionRule::new("edit", "*", PermissionEffect::Deny),
        PermissionRule::new("write", "*", PermissionEffect::Deny),
        PermissionRule::new("write_file", "*", PermissionEffect::Deny),
        PermissionRule::new("patch", "*", PermissionEffect::Deny),
        PermissionRule::new("shell", "*", PermissionEffect::Ask),
        PermissionRule::new("bash", "*", PermissionEffect::Ask),
    ]);

    let mut general = AgentInfo::default_for("general");
    general.name = "General".into();
    general.description = "General-purpose agent for researching complex questions and executing multi-step tasks. Use this agent to execute multiple units of work in parallel.".into();
    general.mode = AgentMode::Subagent;
    general.permissions.extend([
        PermissionRule::new("question", "*", PermissionEffect::Deny),
        PermissionRule::new("subagent", "*", PermissionEffect::Deny),
        PermissionRule::new("task", "*", PermissionEffect::Deny),
    ]);

    let mut explore = AgentInfo::default_for("explore");
    explore.name = "Explore".into();
    explore.description = "Fast agent specialized for exploring codebases: find files by patterns, search keywords, or answer questions about the codebase. Specify thoroughness: quick / medium / very thorough.".into();
    explore.system = Some(PROMPT_EXPLORE.into());
    explore.mode = AgentMode::Subagent;
    explore.permissions = vec![
        PermissionRule::new("*", "*", PermissionEffect::Deny),
        PermissionRule::new("shell", "*", PermissionEffect::Allow),
        PermissionRule::new("grep", "*", PermissionEffect::Allow),
        PermissionRule::new("glob", "*", PermissionEffect::Allow),
        PermissionRule::new("webfetch", "*", PermissionEffect::Allow),
        PermissionRule::new("websearch", "*", PermissionEffect::Allow),
        PermissionRule::new("read", "*", PermissionEffect::Allow),
        PermissionRule::new("read", "*.env", PermissionEffect::Ask),
        PermissionRule::new("read", "*.env.*", PermissionEffect::Ask),
        PermissionRule::new("read", "*.env.example", PermissionEffect::Allow),
        PermissionRule::new("subagent", "*", PermissionEffect::Deny),
        PermissionRule::new("external_directory", "*", PermissionEffect::Allow),
    ];

    let mut compaction = AgentInfo::default_for("compaction");
    compaction.name = "Compaction".into();
    compaction.hidden = true;

    let mut title = AgentInfo::default_for("title");
    title.name = "Title".into();
    title.hidden = true;
    title.system = Some(PROMPT_TITLE.into());
    title.permissions = vec![PermissionRule::new("*", "*", PermissionEffect::Deny)];

    let mut summary = AgentInfo::default_for("summary");
    summary.name = "Summary".into();
    summary.hidden = true;
    summary.system = Some(PROMPT_SUMMARY.into());
    summary.permissions = vec![PermissionRule::new("*", "*", PermissionEffect::Deny)];

    vec![build, plan, general, explore, compaction, title, summary]
}

// ---------------------------------------------------------------- frontmatter

/// 文档 15 阶段 R：frontmatter 容错（对齐 opencode `config/markdown.ts` 的
/// `sanitize`）。其他 agent 允许 frontmatter 值里出现未加引号的冒号或前置 tag
/// （`[Tag] text`）；把这些值改写成 YAML block scalar `|-` 再重试，避免
/// 一条非法值导致整个 frontmatter 被丢弃。仅对「键: 值」行且值确实有问题时改写。
pub fn sanitize_frontmatter(yaml: &str) -> String {
    yaml.split('\n')
        .map(|line| {
            let trimmed = line.trim_start();
            // 注释 / 空行 / 已缩进（block scalar 内容或嵌套）保持原样
            if trimmed.starts_with('#') || trimmed.is_empty() || line.starts_with(char::is_whitespace) && line.len() != trimmed.len() {
                return line.to_owned();
            }
            let Some(colon) = line.find(':') else { return line.to_owned() };
            let key = &line[..colon];
            // key 必须是 [a-zA-Z_][a-zA-Z0-9_]*（允许尾部空格）
            let k = key.trim_end();
            if k.is_empty() || !k.chars().next().unwrap().is_ascii_alphabetic() && !k.starts_with('_') {
                return line.to_owned();
            }
            if !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return line.to_owned();
            }
            let value = line[colon + 1..].trim();
            if value.is_empty() || value == ">" || value == "|"
                || value.starts_with('"') || value.starts_with('\'')
            {
                return line.to_owned();
            }
            // 前置 tag：`[Tag] text` / `{...} text`（闭合括号后还有非空白）
            let tagged = (value.starts_with('[') && value.contains("] "))
                || (value.starts_with('{') && value.contains("} "));
            if !value.contains(':') && !tagged {
                return line.to_owned();
            }
            vec![format!("{k}: |-"), format!("  {value}")].join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 拆 YAML frontmatter 与正文；没有 frontmatter 时正文即全部内容。
/// 文档 15 阶段 R：YAML 解析失败时用 `sanitize_frontmatter` 容错重试（对齐
/// opencode `ConfigMarkdown.parse` 的 try/catch 回退）。
pub fn split_frontmatter(content: &str) -> (serde_yaml::Value, String) {
    let normalized = content.replace("\r\n", "\n");
    if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            let yaml = &rest[..end];
            let body = rest[end + 4..].trim_start_matches('\n');
            let value = serde_yaml::from_str(yaml)
                .or_else(|_| serde_yaml::from_str(&sanitize_frontmatter(yaml)))
                .unwrap_or(serde_yaml::Value::Null);
            return (value, body.trim().to_owned());
        }
    }
    (serde_yaml::Value::Null, normalized.trim().to_owned())
}

fn y_str(v: &serde_yaml::Value, key: &str) -> Option<String> {
    match v.get(key)? {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        serde_yaml::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}
fn y_bool(v: &serde_yaml::Value, key: &str) -> Option<bool> {
    match v.get(key)? {
        serde_yaml::Value::Bool(b) => Some(*b),
        serde_yaml::Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" => Some(true),
            "false" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}
fn y_num(v: &serde_yaml::Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        serde_yaml::Value::Number(n) => n.as_f64(),
        serde_yaml::Value::String(s) => s.parse().ok(),
        _ => None,
    }
}
fn y_usize(v: &serde_yaml::Value, key: &str) -> Option<usize> {
    y_num(v, key).map(|n| n as usize)
}

/// v1 `permission: {edit: deny, bash: ask}` / `tools: {write: false}`
/// 与 v2 `permissions: [{action,resource,effect}]` 都转成规则集。
fn parse_rules(v: &serde_yaml::Value) -> Ruleset {
    let mut out = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    // 文档 15 阶段 R：对齐 opencode `config/plugin/agent.ts` 的 expandPermissions——
    // 只对 pathActions（external_directory/read/edit）的规则资源展开 ~/$HOME；
    // bash 资源是原始 shell 文本，不改写。
    let expand = |action: &str, resource: String| -> String {
        if is_path_action(action) {
            expand_home(&resource, &home)
        } else {
            resource
        }
    };
    if let Some(serde_yaml::Value::Sequence(items)) = v.get("permissions") {
        for item in items {
            let action = y_str(item, "action").unwrap_or_else(|| "*".into());
            let resource = y_str(item, "resource").unwrap_or_else(|| "*".into());
            let effect = match y_str(item, "effect").as_deref() {
                Some("allow") => PermissionEffect::Allow,
                Some("deny") => PermissionEffect::Deny,
                _ => PermissionEffect::Ask,
            };
            out.push(PermissionRule::new(&action, expand(&action, resource), effect));
        }
    }
    if let Some(serde_yaml::Value::Mapping(map)) = v.get("permission") {
        for (k, val) in map {
            let action = k.as_str().unwrap_or("*").to_owned();
            let effect = match val.as_str().unwrap_or("ask") {
                "allow" => PermissionEffect::Allow,
                "deny" => PermissionEffect::Deny,
                _ => PermissionEffect::Ask,
            };
            out.push(PermissionRule::new(action, "*", effect));
        }
    }
    if let Some(serde_yaml::Value::Mapping(map)) = v.get("tools") {
        for (k, val) in map {
            let enabled = match val {
                serde_yaml::Value::Bool(b) => *b,
                serde_yaml::Value::String(s) => s == "true" || s == "allow",
                _ => true,
            };
            let action = match k.as_str().unwrap_or("") {
                "write" | "patch" => "edit".to_owned(),
                other => other.to_owned(),
            };
            out.push(PermissionRule::new(
                action,
                "*",
                if enabled {
                    PermissionEffect::Allow
                } else {
                    PermissionEffect::Deny
                },
            ));
        }
    }
    out
}

fn parse_string_map(v: &serde_yaml::Value, key: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(serde_yaml::Value::Mapping(map)) = v.get(key) {
        for (k, val) in map {
            if let (Some(k), Some(s)) = (k.as_str(), val.as_str()) {
                out.insert(k.to_owned(), s.to_owned());
            }
        }
    }
    out
}

/// 从 markdown 解析一个 agent。`force_primary` 对应 opencode 的 `mode/` 目录。
pub fn load_markdown(id: &str, content: &str, force_primary: bool) -> Result<Option<AgentInfo>> {
    let (fm, body) = split_frontmatter(content);
    if !fm.is_mapping() && body.is_empty() {
        return Ok(None);
    }
    let mut info = AgentInfo::default_for(id);
    if let Some(name) = y_str(&fm, "name") {
        info.name = name;
    }
    if let Some(desc) = y_str(&fm, "description") {
        info.description = desc;
    }
    if let Some(mode) = y_str(&fm, "mode") {
        info.mode = match mode.as_str() {
            "subagent" => AgentMode::Subagent,
            "all" => AgentMode::All,
            _ => AgentMode::Primary,
        };
    }
    if force_primary {
        info.mode = AgentMode::Primary;
    }
    if let Some(hidden) = y_bool(&fm, "hidden") {
        info.hidden = hidden;
    }
    if let Some(color) = y_str(&fm, "color") {
        // opencode 只接受 #RRGGBB；非法值忽略而不是丢弃整个 agent
        let bytes = color.as_bytes();
        if color.len() == 7 && color.starts_with('#') && bytes[1..].iter().all(u8::is_ascii_hexdigit) {
            info.color = Some(color);
        }
    }
    if let Some(model) = y_str(&fm, "model") {
        // `provider/model#variant`
        if let Some((m, v)) = model.split_once('#') {
            info.model = Some(m.to_owned());
            info.variant = Some(v.to_owned());
        } else {
            info.model = Some(model);
        }
    }
    if let Some(variant) = y_str(&fm, "variant") {
        info.variant = Some(variant);
    }
    info.temperature = y_num(&fm, "temperature");
    info.top_p = y_num(&fm, "top_p");
    info.steps = y_usize(&fm, "steps").or_else(|| y_usize(&fm, "maxSteps"));
    info.disabled = y_bool(&fm, "disabled")
        .or_else(|| y_bool(&fm, "disable"))
        .unwrap_or(false);
    if let Some(request) = fm.get("request") {
        info.request_headers = parse_string_map(request, "headers");
        if let Some(serde_yaml::Value::Mapping(map)) = request.get("body") {
            for (k, val) in map {
                if let Some(k) = k.as_str() {
                    info.request_body.insert(
                        k.to_owned(),
                        serde_json::to_value(val).unwrap_or(Value::Null),
                    );
                }
            }
        }
    }
    let extra = parse_rules(&fm);
    if !extra.is_empty() {
        info.permissions.extend(extra);
    }
    // 正文优先作为系统提示词（opencode v2 用正文覆盖 frontmatter.system）
    if !body.is_empty() {
        info.system = Some(body);
    } else if let Some(system) = y_str(&fm, "system").or_else(|| y_str(&fm, "prompt")) {
        info.system = Some(system);
    }
    // v1 `options` 与未知字段都归入 options（兼容 opencode 的 StructWithRest）
    if let Some(serde_yaml::Value::Mapping(map)) = fm.get("options") {
        for (k, val) in map {
            if let Some(k) = k.as_str() {
                info.options.insert(
                    k.to_owned(),
                    serde_json::to_value(val).unwrap_or(Value::Null),
                );
            }
        }
    }
    if let serde_yaml::Value::Mapping(map) = &fm {
        let known = [
            "name", "description", "mode", "hidden", "color", "model", "variant",
            "temperature", "top_p", "steps", "maxSteps", "disabled", "disable",
            "system", "prompt", "permissions", "permission", "tools", "request", "options",
        ];
        for (k, val) in map {
            if let Some(k) = k.as_str() {
                if !known.contains(&k) {
                    info.options.insert(
                        k.to_owned(),
                        serde_json::to_value(val).unwrap_or(Value::Null),
                    );
                }
            }
        }
    }
    Ok(Some(info))
}

// ---------------------------------------------------------------- 发现与注册

pub const AGENT_DIRS: [&str; 4] = ["agent", "agents", "mode", "modes"];

/// 扫描若干根目录下的 `agent|agents|mode|modes/**/*.md`。
pub fn discover(roots: &[PathBuf]) -> Result<Vec<(String, AgentInfo)>> {
    let mut out = Vec::new();
    for root in roots {
        for dir in AGENT_DIRS {
            let base = root.join(dir);
            if !base.exists() {
                continue;
            }
            for entry in walkdir::WalkDir::new(&base)
                .follow_links(true)
                .into_iter()
                .filter_map(Result::ok)
            {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("md") {
                    continue;
                }
                let rel = path.strip_prefix(&base).unwrap_or(path);
                let id = rel
                    .with_extension("")
                    .to_string_lossy()
                    .replace('\\', "/");
                let content = std::fs::read_to_string(path)
                    .with_context(|| format!("读取 {}", path.display()))?;
                if let Some(info) = load_markdown(&id, &content, dir.starts_with("mode"))? {
                    out.push((id, info));
                }
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// 默认搜索路径：`~/.config/jita` 与项目 `.jita`。
pub fn default_roots(project: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".config").join("jita"));
    }
    roots.push(project.join(".jita"));
    roots
}

pub fn load_default_agent(config_path: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Config {
        default_agent: Option<String>,
    }
    let text = std::fs::read_to_string(config_path).ok()?;
    toml::from_str::<Config>(&text).ok()?.default_agent
}

#[derive(Clone, Debug)]
pub struct AgentRegistry {
    pub agents: BTreeMap<String, AgentInfo>,
    pub default_id: String,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::builtins()
    }
}

impl AgentRegistry {
    pub fn builtins() -> Self {
        let agents = builtins()
            .into_iter()
            .map(|a| (a.id.clone(), a))
            .collect();
        Self {
            agents,
            default_id: "build".into(),
        }
    }

    /// 加载自定义 agent：覆盖同 id 的内置定义（`disabled` 则移除）。
    pub fn load_paths(&mut self, roots: &[PathBuf], default_agent: Option<&str>) -> Result<usize> {
        let found = discover(roots)?;
        let n = found.len();
        for (id, custom) in found {
            if custom.disabled {
                self.agents.remove(&id);
                continue;
            }
            match self.agents.get_mut(&id) {
                Some(existing) => merge(existing, custom),
                None => {
                    self.agents.insert(id, custom);
                }
            }
        }
        if let Some(id) = default_agent {
            if self.agents.get(id).is_some_and(|a| a.is_selectable()) {
                self.default_id = id.to_owned();
            }
        }
        Ok(n)
    }

    /// 从默认路径加载（含 `config.toml` 的 `default_agent`）。
    pub fn load_default(&mut self, project: &Path) -> Result<usize> {
        let roots = default_roots(project);
        let default_agent = roots
            .first()
            .and_then(|r| load_default_agent(&r.join("config.toml")));
        self.load_paths(&roots, default_agent.as_deref())
    }

    pub fn resolve(&self, id: Option<&str>) -> Option<&AgentInfo> {
        let id = id.unwrap_or(&self.default_id);
        self.agents.get(id).or_else(|| self.agents.get(&self.default_id))
    }

    pub fn get(&self, id: &str) -> Option<&AgentInfo> {
        self.agents.get(id)
    }

    pub fn selectable(&self) -> Vec<&AgentInfo> {
        self.agents.values().filter(|a| a.is_selectable()).collect()
    }

    pub fn all(&self) -> Vec<&AgentInfo> {
        self.agents.values().collect()
    }

    /// `@general` 之类的提及：返回第一个非隐藏子 agent。
    pub fn mentioned(&self, text: &str) -> Option<&AgentInfo> {
        text.split_whitespace()
            .filter_map(|w| w.strip_prefix('@'))
            .find_map(|name| self.agents.get(name))
            .filter(|a| a.mode != AgentMode::Primary || a.hidden)
    }
}

/// 自定义字段覆盖内置字段；权限追加（后加载优先）。
fn merge(base: &mut AgentInfo, custom: AgentInfo) {
    base.name = if custom.name == custom.id { base.name.clone() } else { custom.name };
    if !custom.description.is_empty() {
        base.description = custom.description;
    }
    base.mode = custom.mode;
    base.hidden = custom.hidden;
    if custom.system.is_some() {
        base.system = custom.system;
    }
    if custom.model.is_some() {
        base.model = custom.model;
    }
    if custom.variant.is_some() {
        base.variant = custom.variant;
    }
    if custom.temperature.is_some() {
        base.temperature = custom.temperature;
    }
    if custom.top_p.is_some() {
        base.top_p = custom.top_p;
    }
    if custom.steps.is_some() {
        base.steps = custom.steps;
    }
    if custom.color.is_some() {
        base.color = custom.color;
    }
    base.permissions.extend(custom.permissions);
    base.tools.extend(custom.tools);
    base.request_headers.extend(custom.request_headers);
    base.request_body.extend(custom.request_body);
    base.options.extend(custom.options);
    base.disabled = custom.disabled;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_agents_match_opencode() {
        let reg = AgentRegistry::builtins();
        assert_eq!(reg.agents.len(), 7);
        assert_eq!(reg.default_id, "build");
        assert_eq!(reg.get("build").unwrap().name, "Build");
        assert_eq!(reg.get("general").unwrap().mode, AgentMode::Subagent);
        assert_eq!(reg.get("explore").unwrap().mode, AgentMode::Subagent);
        assert!(reg.get("title").unwrap().hidden);
        assert!(reg.get("summary").unwrap().hidden);
        assert!(reg.get("compaction").unwrap().hidden);
        // title / summary 不允许任何工具
        assert_eq!(
            reg.get("title").unwrap().permissions[0].effect,
            PermissionEffect::Deny
        );
        // plan 只读
        assert_eq!(
            crate::permission::evaluate("edit", "a.rs", &reg.get("plan").unwrap().permissions).effect,
            PermissionEffect::Deny
        );
        assert_eq!(
            crate::permission::evaluate("shell", "ls", &reg.get("plan").unwrap().permissions).effect,
            PermissionEffect::Ask
        );
        assert_eq!(reg.selectable().len(), 2, "可选主 agent：build / plan");
    }

    #[test]
    fn frontmatter_sanitize_retries_unquoted_colon_and_tag() {
        // 值里未加引号的冒号（gray-matter 场景）不应让整个 frontmatter 被丢弃
        let md = "---\ndescription: Fix: the login bug\nmode: subagent\n---\nA body prompt";
        let (fm, body) = split_frontmatter(md);
        assert_eq!(
            fm.get("description").and_then(|v| v.as_str()),
            Some("Fix: the login bug"),
            "sanitize 应把含冒号的值恢复为字符串：{fm:?}"
        );
        assert_eq!(fm.get("mode").and_then(|v| v.as_str()), Some("subagent"));
        assert_eq!(body, "A body prompt");
        // 前置 tag
        let md2 = "---\ndescription: [Beta] review diff\n---\nBody";
        let (fm2, _) = split_frontmatter(md2);
        assert_eq!(
            fm2.get("description").and_then(|v| v.as_str()),
            Some("[Beta] review diff"),
            "前置 tag 应容错：{fm2:?}"
        );
        let info = load_markdown("x", md, false).unwrap().unwrap();
        assert_eq!(info.description, "Fix: the login bug");
    }

    #[test]
    fn parse_rules_expands_home_only_for_path_actions() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        // 含 pathActions 的 v2 permissions（YAML 序列）
        let content = "---\npermissions:\n  - action: read\n    resource: ~/secret\n    effect: deny\n  - action: bash\n    resource: $HOME/private/**\n    effect: deny\n---\nBody";
        let info = load_markdown("x", content, false).unwrap().unwrap();
        let read = info.permissions.iter()
            .find(|r| r.action == "read" && r.effect == PermissionEffect::Deny).unwrap();
        assert_eq!(read.resource, home.join("secret").display().to_string(),
            "path 动作规则资源应展开 ~/{home:?}：{:?}", info.permissions);
        let bash = info.permissions.iter()
            .find(|r| r.action == "bash").unwrap();
        assert_eq!(bash.resource, "$HOME/private/**",
            "非 path 动作（bash）不应改写 shell 文本：{:?}", info.permissions);
    }

    #[test]
    fn frontmatter_v2_and_body_as_system() {
        let md = r##"---
description: A reviewer
mode: subagent
model: qwen3.5:0.8b#thinking
temperature: 0.2
steps: 12
hidden: false
color: "#8fa3ff"
permissions:
  - action: edit
    resource: "*.rs"
    effect: deny
---
You review code carefully.
"##;
        let info = load_markdown("reviewer", md, false).unwrap().unwrap();
        assert_eq!(info.description, "A reviewer");
        assert_eq!(info.mode, AgentMode::Subagent);
        assert_eq!(info.model.as_deref(), Some("qwen3.5:0.8b"));
        assert_eq!(info.variant.as_deref(), Some("thinking"));
        assert_eq!(info.system.as_deref(), Some("You review code carefully."));
        assert_eq!(info.steps, Some(12));
        assert_eq!(info.temperature, Some(0.2));
        assert_eq!(info.color.as_deref(), Some("#8fa3ff"));
        assert_eq!(
            crate::permission::evaluate("edit", "a.rs", &info.permissions).effect,
            PermissionEffect::Deny
        );
    }

    #[test]
    fn frontmatter_v1_legacy_fields() {
        let md = r#"---
description: legacy reviewer
prompt: Legacy prompt text
tools:
  write: false
  bash: true
permission:
  edit: deny
  external_directory: ask
maxSteps: 7
temperature: 0.5
disable: true
options:
  custom: 3
---
"#;
        let info = load_markdown("legacy", md, false).unwrap().unwrap();
        assert!(info.disabled);
        assert_eq!(info.steps, Some(7));
        assert_eq!(info.system.as_deref(), Some("Legacy prompt text"));
        assert_eq!(
            crate::permission::evaluate("edit", "x", &info.permissions).effect,
            PermissionEffect::Deny
        );
        assert_eq!(
            crate::permission::evaluate("bash", "x", &info.permissions).effect,
            PermissionEffect::Allow
        );
        assert!(info.options.contains_key("custom"));
    }

    #[test]
    fn frontmatter_without_yaml_uses_whole_body() {
        let info = load_markdown("plain", "Just a prompt", false).unwrap().unwrap();
        assert_eq!(info.system.as_deref(), Some("Just a prompt"));
        assert_eq!(info.mode, AgentMode::Primary);
    }

    #[test]
    fn discover_and_override_builtin() {
        let root = std::env::temp_dir().join(format!("jita-agent-def-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("agent/nested")).unwrap();
        std::fs::write(
            root.join("agent/build.md"),
            "---\ndescription: Custom build\n---\nMy build prompt\n",
        )
        .unwrap();
        std::fs::write(
            root.join("agent/nested/helper.md"),
            "---\nmode: subagent\n---\nHelp\n",
        )
        .unwrap();
        std::fs::write(root.join("agent/killed.md"), "---\ndisabled: true\n---\n").unwrap();
        let mut reg = AgentRegistry::builtins();
        let n = reg.load_paths(&[root.clone()], None).unwrap();
        assert_eq!(n, 3);
        assert_eq!(reg.get("build").unwrap().description, "Custom build");
        assert_eq!(reg.get("build").unwrap().system.as_deref(), Some("My build prompt"));
        assert_eq!(reg.get("nested/helper").unwrap().mode, AgentMode::Subagent);
        assert!(reg.get("killed").is_none());
        // 覆盖内置后再加载一个 disabled 的同名文件会移除它
        std::fs::write(root.join("agent/build.md"), "---\ndisabled: true\n---\n").unwrap();
        reg.load_paths(&[root.clone()], None).unwrap();
        assert!(reg.get("build").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mention_resolves_subagents_and_default_agent_is_configurable() {
        let mut reg = AgentRegistry::builtins();
        assert_eq!(reg.mentioned("@general please explore").unwrap().id, "general");
        reg.load_paths(&[], Some("plan")).unwrap();
        assert_eq!(reg.default_id, "plan");
        assert_eq!(reg.resolve(None).unwrap().id, "plan");
    }
}
