//! 权限系统（对齐 opencode `schema/permission.ts` + `core/permission.ts`）。
//!
//! 规则 `{action, resource, effect}`，**最后一条匹配优先**（last-match wins）。
//! 动作与资源都支持 `*` / `?` 通配；路径类动作会展开 `~` / `$HOME`。
//! 未匹配到任何规则时默认 `ask`（不静默放行）。

use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PermissionEffect {
    Allow,
    Deny,
    Ask,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PermissionRule {
    pub action: String,
    pub resource: String,
    pub effect: PermissionEffect,
}

impl PermissionRule {
    pub fn new(
        action: impl Into<String>,
        resource: impl Into<String>,
        effect: PermissionEffect,
    ) -> Self {
        Self {
            action: action.into(),
            resource: resource.into(),
            effect,
        }
    }
}

pub type Ruleset = Vec<PermissionRule>;

/// 资源是文件系统路径的动作（opencode: `external_directory` / `read` / `edit`）。
pub const PATH_ACTIONS: [&str; 3] = ["external_directory", "read", "edit"];

pub fn is_path_action(action: &str) -> bool {
    PATH_ACTIONS.contains(&action)
}

/// 通配匹配：`*` 跨任意字符（含 `/`），`?` 匹配一个字符。
pub fn wildcard_match(input: &str, pattern: &str, ignore_case: bool) -> bool {
    let (s, p): (Vec<char>, Vec<char>) = if ignore_case {
        (
            input.to_lowercase().chars().collect(),
            pattern.to_lowercase().chars().collect(),
        )
    } else {
        (input.chars().collect(), pattern.chars().collect())
    };
    let (n, m) = (s.len(), p.len());
    // dp[j] = s[..i] 是否匹配 p[..j]
    let mut dp = vec![false; m + 1];
    dp[0] = true;
    for i in 0..=n {
        let mut next = vec![false; m + 1];
        if i < n {
            // 第 i 个字符已经消费：用 p 匹配 s[..i+1]
        }
        for j in 1..=m {
            next[j] = match p[j - 1] {
                '*' => next[j - 1] || dp[j],
                '?' => i > 0 && dp[j - 1],
                c => i > 0 && dp[j - 1] && s[i - 1] == c,
            };
        }
        if i == 0 {
            // 空输入只能由连续 * 匹配
            dp = vec![false; m + 1];
            dp[0] = true;
            for j in 1..=m {
                dp[j] = p[j - 1] == '*' && dp[j - 1];
            }
        } else {
            dp = next;
        }
    }
    dp[m]
}

/// 合并多个规则集后求值：后面的规则集优先，集合内最后一条匹配优先。
/// `ignore_case` 对齐 opencode `core/permission.ts` 的 `ignoresCase`（darwin 路径大小写）。
pub fn evaluate_many_case(
    action: &str,
    resource: &str,
    rulesets: &[&Ruleset],
    ignore_case: bool,
) -> PermissionRule {
    for rules in rulesets.iter().rev() {
        if let Some(rule) = rules
            .iter()
            .rev()
            .find(|r| {
                wildcard_match(action, &r.action, ignore_case)
                    && wildcard_match(resource, &r.resource, ignore_case)
            })
        {
            return rule.clone();
        }
    }
    PermissionRule::new(action, "*", PermissionEffect::Ask)
}

pub fn evaluate_many(action: &str, resource: &str, rulesets: &[&Ruleset]) -> PermissionRule {
    evaluate_many_case(action, resource, rulesets, false)
}

pub fn evaluate(action: &str, resource: &str, rules: &Ruleset) -> PermissionRule {
    evaluate_many(action, resource, &[rules])
}

/// 默认规则（opencode `schema/agent.ts` 的 `Info.default`）。
pub fn default_rules() -> Ruleset {
    vec![
        PermissionRule::new("*", "*", PermissionEffect::Allow),
        PermissionRule::new("read", "*.env", PermissionEffect::Ask),
        PermissionRule::new("read", "*.env.*", PermissionEffect::Ask),
        PermissionRule::new("read", "*.env.example", PermissionEffect::Allow),
        // 文档 15 阶段 K：访问工作区外路径需要 external_directory 批准
        // （对齐 opencode 默认行为；explore agent 覆盖为 allow）。
        PermissionRule::new("external_directory", "*", PermissionEffect::Ask),
    ]
}

pub fn expand_home(resource: &str, home: &std::path::Path) -> String {
    let home = home.display().to_string();
    if resource == "~" || resource == "$HOME" {
        return home;
    }
    for prefix in ["~/", "$HOME/", "$HOME\\"] {
        if let Some(rel) = resource.strip_prefix(prefix) {
            return format!("{}/{}", home.trim_end_matches('/'), rel.replace('\\', "/"));
        }
    }
    resource.to_owned()
}

/// 词法规范化路径（去掉 `.` 分量；`..` 分量按目录回退）。
/// 不访问文件系统，因此目标文件不存在时也能判断越界。
fn lexically_normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 文档 15 阶段 K：判断工具路径是否越出工作区，返回需要
/// `external_directory` 权限的外部目录字符串；`None` 表示在工作区内。
///
/// - 展开 `~` / `$HOME`（对齐 opencode `pathActions` 的路径展开）；
/// - 绝对路径直接参与判断，相对路径按 `workspace` 拼接；
/// - 含 `..` 的路径交给 `safe_path` 硬拒绝，这里不视为 external_directory；
/// - 授权粒度取「包含目标的目录」（父目录），不依赖文件系统状态，纯词法确定。
pub fn external_directory(raw: &str, workspace: &Path, home: &Path) -> Option<String> {
    if raw.is_empty() || raw == "*" || raw.contains("..") {
        return None;
    }
    let expanded = expand_home(raw, home);
    let p = Path::new(&expanded);
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace.join(p)
    };
    let normalized = lexically_normalize(&resolved);
    let ws = lexically_normalize(workspace);
    if normalized.starts_with(&ws) {
        return None;
    }
    let dir = normalized.parent().unwrap_or(&normalized).to_path_buf();
    Some(dir.display().to_string())
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Reply {
    Once,
    Always,
    Reject,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionRequest {
    pub id: String,
    pub action: String,
    pub resources: Vec<String>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    Ask(PermissionRequest),
    /// 无人值守时遇到必须由人批准的操作：不执行、不挂住，
    /// 返回结构化请求让上层记录 `needs_human`，agent 可以继续做别的事。
    NeedsHuman(PermissionRequest),
}

/// 文档 15 阶段 P：结构化拒绝（对齐 opencode `core/permission.ts` 的
/// `BlockedError`：permission / resources / rules / reason）。用于
/// `assert_not_denied` 与 GDK 拒绝日志，让「为什么没执行」可重放。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocked {
    pub action: String,
    pub resources: Vec<String>,
    /// 命中的相关规则（对齐 opencode `relevant(input, rules)`）
    pub rules: Ruleset,
    pub reason: Option<String>,
}

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 用户「总是允许」规则的持久化文件（对齐 opencode `core/permission/saved.ts`）。
/// 与 agent/command/skill 同在 `~/.config/jita/`；无 HOME 时退回项目 `.jita/`。
pub fn saved_path() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".config")
            .join("jita")
            .join("permission.json")
    } else {
        PathBuf::from(".jita").join("permission.json")
    }
}

pub fn load_saved(path: &Path) -> Ruleset {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Ruleset>(&s).ok())
        .unwrap_or_default()
}

pub fn save_saved(path: &Path, rules: &Ruleset) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(rules)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(path, text)
}

/// 权限闸门：把 agent 规则 + 用户「总是允许」的保存规则合并后求值。
#[derive(Clone, Debug)]
pub struct PermissionGate {
    pub rules: Ruleset,
    pub saved: Ruleset,
}

impl PermissionGate {
    pub fn new(rules: Ruleset) -> Self {
        Self {
            rules,
            saved: Vec::new(),
        }
    }

    /// 用已持久化的「总是允许」规则构造闸门（重启 / 新会话后仍生效）。
    pub fn with_saved(rules: Ruleset, saved: Ruleset) -> Self {
        Self { rules, saved }
    }

    pub fn effect(&self, action: &str, resource: &str) -> PermissionEffect {
        evaluate_many(action, resource, &[&self.rules, &self.saved]).effect
    }

    /// 文档 15 阶段 P：路径类动作的资源展开 ~ / $HOME（对齐 opencode pathActions）。
    fn expand_resources(action: &str, resources: &[String]) -> Vec<String> {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        if is_path_action(action) {
            resources.iter().map(|r| expand_home(r, &home)).collect()
        } else {
            resources.to_vec()
        }
    }

    /// 对齐 opencode `evaluateInput`：对**全部**资源求值（不是只看第一个），
    /// 路径动作在 darwin 忽略大小写（`ignoresCase`）。
    fn effects_for_expanded(&self, action: &str, expanded: &[String]) -> Vec<PermissionEffect> {
        let ignore_case = is_path_action(action) && cfg!(target_os = "macos");
        expanded
            .iter()
            .map(|r| {
                evaluate_many_case(action, r, &[&self.rules, &self.saved], ignore_case).effect
            })
            .collect()
    }

    /// 公开：对多个资源分别求值（对齐 opencode 的 `resources.map(evaluate)`）。
    pub fn effects_for(&self, action: &str, resources: &[String]) -> Vec<PermissionEffect> {
        let expanded = Self::expand_resources(action, resources);
        self.effects_for_expanded(action, &expanded)
    }

    /// 对齐 opencode `allows`：True 仅当规则已 allow，**永不询问用户**。
    pub fn allows(&self, action: &str, resource: &str) -> bool {
        self.effects_for(action, &[resource.to_owned()])
            .first()
            .is_some_and(|e| *e == PermissionEffect::Allow)
    }

    /// 对齐 opencode `assertNotDenied`：只在规则 deny 时失败，**永不询问用户**；
    /// ask / allow 都通过。返回结构化 `Blocked`（含命中规则与 reason）。
    pub fn assert_not_denied(&self, action: &str, resources: &[String]) -> Result<(), Blocked> {
        let expanded = Self::expand_resources(action, resources);
        let effects = self.effects_for_expanded(action, &expanded);
        if effects.contains(&PermissionEffect::Deny) {
            let ignore_case = is_path_action(action) && cfg!(target_os = "macos");
            let mut rules = Ruleset::new();
            for rs in [&self.rules, &self.saved] {
                for r in rs {
                    if wildcard_match(action, &r.action, ignore_case) {
                        rules.push(r.clone());
                    }
                }
            }
            return Err(Blocked {
                action: action.to_owned(),
                resources: expanded,
                rules,
                reason: Some(format!("Permission denied: {action}")),
            });
        }
        Ok(())
    }

    /// 对齐 opencode 的 `evaluateInput` 多资源汇总：任一 deny → deny，
    /// 任一 ask → ask，否则 allow。`unattended` 只表示「当前无人可批准」，
    /// 其规则内容不再作为全局放行开关（旧 `allow` 语义已移除）：显式规则或
    /// 用户持久化的 `always` allow 已经把结果变成 allow；仍是 ask 的一律
    /// 返回 `NeedsHuman`。
    pub fn ask_with_unattended(
        &self,
        action: &str,
        resources: &[String],
        message: &str,
        unattended: Option<&Ruleset>,
    ) -> Decision {
        let expanded = Self::expand_resources(action, resources);
        let effects = self.effects_for_expanded(action, &expanded);
        let effect = if effects.contains(&PermissionEffect::Deny) {
            PermissionEffect::Deny
        } else if effects.contains(&PermissionEffect::Ask) {
            PermissionEffect::Ask
        } else {
            PermissionEffect::Allow
        };
        match effect {
            PermissionEffect::Allow => Decision::Allow,
            PermissionEffect::Deny => Decision::Deny,
            PermissionEffect::Ask => {
                let mut req = PermissionRequest {
                    id: format!(
                        "per_{}_{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis(),
                        REQUEST_COUNTER.fetch_add(1, Ordering::SeqCst)
                    ),
                    action: action.to_owned(),
                    resources: expanded,
                    message: message.to_owned(),
                };
                if unattended.is_some() {
                    req.message = format!(
                        "{}（无人值守：必须由人批准，已暂停该操作）",
                        req.message
                    );
                    Decision::NeedsHuman(req)
                } else {
                    Decision::Ask(req)
                }
            }
        }
    }

    /// 单资源/通用入口；保持原有 `ask` 签名与行为（单资源零回归）。
    pub fn ask(&self, action: &str, resources: &[String], message: &str) -> Decision {
        self.ask_with_unattended(action, resources, message, None)
    }

    /// 是否处于无人值守模式。环境变量名保留，但值不再有
    /// 「allow=全局放行」的含义：只要设置就表示没人能批准。
    pub fn unattended_requested() -> bool {
        std::env::var_os("JITA_PERMISSION_UNATTENDED").is_some()
    }

    /// 只检查用户持久化的 `always` allow 规则（不含 agent 默认规则）。
    /// 无人值守时外部副作用等「必须由人批准」的操作靠它放行。
    pub fn saved_allows(&self, action: &str, resource: &str) -> bool {
        evaluate_many(action, resource, &[&self.saved]).effect == PermissionEffect::Allow
    }

    /// 处理用户的批准回复；`always` 会持久化一条 allow 规则（内存）。
    pub fn reply(&mut self, request: &PermissionRequest, reply: Reply) -> Decision {
        match reply {
            Reply::Once => Decision::Allow,
            Reply::Reject => Decision::Deny,
            Reply::Always => {
                for resource in &request.resources {
                    self.saved.push(PermissionRule::new(
                        request.action.clone(),
                        resource.clone(),
                        PermissionEffect::Allow,
                    ));
                }
                Decision::Allow
            }
        }
    }

    /// 文档 15 阶段 G：处理回复并把 `always` 规则落盘到 `path`。
    /// 运行时 GDK 子进程与 GUI 主进程靠这个文件传递批准结果。
    pub fn reply_persist(
        &mut self,
        request: &PermissionRequest,
        reply: Reply,
        path: &Path,
    ) -> std::io::Result<Decision> {
        let decision = self.reply(request, reply);
        if matches!(reply, Reply::Always) {
            save_saved(path, &self.saved)?;
        }
        Ok(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_matches_across_slashes() {
        assert!(wildcard_match("src/a/b.rs", "src/*", false));
        assert!(wildcard_match("foo.env", "*.env", false));
        assert!(!wildcard_match("foo.env.example", "*.env", false));
        assert!(wildcard_match("a?c", "a?c", false));
        assert!(wildcard_match("ABC", "abc", true));
        assert!(!wildcard_match("ABC", "abc", false));
        assert!(wildcard_match("", "*", false));
    }

    #[test]
    fn last_matching_rule_wins_and_default_is_ask() {
        let rules = vec![
            PermissionRule::new("*", "*", PermissionEffect::Allow),
            PermissionRule::new("edit", "*.rs", PermissionEffect::Deny),
            PermissionRule::new("edit", "src/main.rs", PermissionEffect::Allow),
        ];
        assert_eq!(evaluate("edit", "src/main.rs", &rules).effect, PermissionEffect::Allow);
        assert_eq!(evaluate("edit", "src/lib.rs", &rules).effect, PermissionEffect::Deny);
        assert_eq!(
            evaluate("something", "x", &Ruleset::new()).effect,
            PermissionEffect::Ask
        );
        // 后面的规则集优先
        let later = vec![PermissionRule::new("edit", "*.rs", PermissionEffect::Allow)];
        assert_eq!(
            evaluate_many("edit", "src/lib.rs", &[&rules, &later]).effect,
            PermissionEffect::Allow
        );
    }

    #[test]
    fn external_directory_detects_paths_outside_workspace() {
        let ws = std::path::Path::new("/proj/ws");
        let home = std::path::Path::new("/home/lmz");
        // 工作区内：相对路径与工作区内绝对路径
        assert_eq!(external_directory("a.txt", ws, home), None);
        assert_eq!(external_directory("src/a.rs", ws, home), None);
        assert_eq!(external_directory("/proj/ws/a.txt", ws, home), None);
        // 工作区外：绝对路径取父目录
        assert_eq!(external_directory("/etc/passwd", ws, home), Some("/etc".into()));
        // ~ 展开后越界，取父目录（home 本身）
        assert_eq!(external_directory("~/secret", ws, home), Some("/home/lmz".into()));
        assert_eq!(external_directory("$HOME/secret", ws, home), Some("/home/lmz".into()));
        // .. 交给 safe_path 硬拒绝，不算 external_directory
        assert_eq!(external_directory("../escape", ws, home), None);
        // 通配/空资源不触发
        assert_eq!(external_directory("*", ws, home), None);
    }

    #[test]
    fn external_directory_defaults_to_ask_and_explore_allows() {
        assert_eq!(
            evaluate("external_directory", "/tmp", &default_rules()).effect,
            PermissionEffect::Ask
        );
        // 用户保存的 allow 规则优先生效
        let gate = PermissionGate::with_saved(
            default_rules(),
            vec![PermissionRule::new("external_directory", "/tmp", PermissionEffect::Allow)],
        );
        assert_eq!(gate.effect("external_directory", "/tmp"), PermissionEffect::Allow);
        assert_eq!(gate.effect("external_directory", "/etc"), PermissionEffect::Ask);
    }

    #[test]
    fn path_action_resources_expand_home() {
        let gate = PermissionGate::new(vec![
            PermissionRule::new("read", "/home/lmz/*", PermissionEffect::Deny),
        ]);
        // read 是 path action：~/secret 展开成 /home/lmz/secret 后命中 deny
        let d = gate.ask("read", &["~/secret".into()], "允许读取？");
        assert_eq!(d, Decision::Deny);
    }

    #[test]
    fn env_files_need_approval_by_default() {
        let rules = default_rules();
        assert_eq!(evaluate("read", ".env", &rules).effect, PermissionEffect::Ask);
        assert_eq!(evaluate("read", "prod.env.local", &rules).effect, PermissionEffect::Ask);
        assert_eq!(
            evaluate("read", ".env.example", &rules).effect,
            PermissionEffect::Allow
        );
        assert_eq!(evaluate("write", "a.rs", &rules).effect, PermissionEffect::Allow);
    }

    #[test]
    fn effects_for_evaluates_all_resources_not_just_first() {
        let gate = PermissionGate::new(vec![
            PermissionRule::new("*", "*", PermissionEffect::Allow),
            PermissionRule::new("read", "*.env", PermissionEffect::Ask),
            PermissionRule::new("read", "secret.rs", PermissionEffect::Deny),
        ]);
        let rs = vec!["a.rs".to_owned(), "prod.env".to_owned(), "secret.rs".to_owned()];
        let fx = gate.effects_for("read", &rs);
        assert_eq!(fx, vec![
            PermissionEffect::Allow, PermissionEffect::Ask, PermissionEffect::Deny,
        ]);
        // ask 汇总：任一 deny → Deny（此前只看第一个资源会漏判）
        assert_eq!(gate.ask("read", &rs, "?"), Decision::Deny);
        // 全 allow 的子集 → Allow；含 ask 的子集 → Ask
        let ok = vec!["a.rs".to_owned(), "b.rs".to_owned()];
        assert_eq!(gate.ask("read", &ok, "?"), Decision::Allow);
        assert!(matches!(gate.ask("read", &["a.rs".into(), "x.env".into()], "?"), Decision::Ask(_)));
    }

    #[test]
    fn allows_and_assert_not_denied_never_ask() {
        let gate = PermissionGate::new(vec![
            PermissionRule::new("*", "*", PermissionEffect::Allow),
            PermissionRule::new("edit", "*.rs", PermissionEffect::Deny),
            PermissionRule::new("read", "*.env", PermissionEffect::Ask),
        ]);
        assert!(gate.allows("write", "a.rs"));
        assert!(!gate.allows("edit", "a.rs"));       // deny
        assert!(!gate.allows("read", ".env"));       // ask 不算 allow，也不询问
        // assert_not_denied：deny → 结构化 Blocked（含命中规则/reason）
        let b = gate.assert_not_denied("edit", &["a.rs".into()]).unwrap_err();
        assert_eq!(b.action, "edit");
        assert_eq!(b.resources, vec!["a.rs".to_owned()]);
        assert!(b.rules.iter().any(|r| r.effect == PermissionEffect::Deny));
        assert!(b.reason.unwrap().contains("denied"));
        // ask / allow 都通过
        assert!(gate.assert_not_denied("read", &[".env".into()]).is_ok());
        assert!(gate.assert_not_denied("write", &["a.rs".into()]).is_ok());
    }

    #[test]
    fn unattended_asks_never_auto_allow_and_become_needs_human() {
        let gate = PermissionGate::new(vec![
            PermissionRule::new("*", "*", PermissionEffect::Ask),
        ]);
        // 无 unattended → 照常询问
        assert!(matches!(gate.ask("shell", &["ls".into()], "?"), Decision::Ask(_)));
        // 旧 `allow` 规则集不再有全局放行效果：ask 一律 needs_human
        let allow = vec![PermissionRule::new("*", "*", PermissionEffect::Allow)];
        assert!(matches!(
            gate.ask_with_unattended("shell", &["ls".into()], "?", Some(&allow)),
            Decision::NeedsHuman(_)
        ));
        // 空规则集同样只是「无人可批准」
        assert!(matches!(
            gate.ask_with_unattended("shell", &["ls".into()], "?", Some(&Vec::new())),
            Decision::NeedsHuman(_)
        ));
        // 用户已持久化 always allow → 照常放行（不需要再询问）
        let saved = PermissionGate::with_saved(
            vec![PermissionRule::new("*", "*", PermissionEffect::Ask)],
            vec![PermissionRule::new("shell", "ls", PermissionEffect::Allow)],
        );
        assert_eq!(
            saved.ask_with_unattended("shell", &["ls".into()], "?", Some(&allow)),
            Decision::Allow
        );
        assert!(saved.saved_allows("shell", "ls"));
        assert!(!saved.saved_allows("shell", "rm -rf /"));
    }

    #[test]
    fn evaluate_many_case_respects_ignore_case() {
        // 规则用小写 *.env，资源用大写 A.ENV：仅在 ignore_case=true 时命中 deny
        let rules = vec![PermissionRule::new("read", "*.env", PermissionEffect::Deny)];
        assert_eq!(evaluate_many("read", "A.ENV", &[&rules]).effect, PermissionEffect::Ask);
        assert_eq!(
            evaluate_many_case("read", "A.ENV", &[&rules], true).effect,
            PermissionEffect::Deny
        );
    }

    #[test]
    fn expand_home_handles_tilde_and_dollar_home() {
        let home = std::path::Path::new("/home/lmz");
        assert_eq!(expand_home("~/secret", home), "/home/lmz/secret");
        assert_eq!(expand_home("$HOME/secret", home), "/home/lmz/secret");
        assert_eq!(expand_home("~", home), "/home/lmz");
        assert_eq!(expand_home("src/*.rs", home), "src/*.rs");
    }


    #[test]
    fn reply_always_persists_rules_and_reloads_into_new_gate() {
        let dir = std::env::temp_dir().join(format!("jita-perm-saved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("permission.json");
        let req = PermissionRequest {
            id: "per_1".into(),
            action: "shell".into(),
            resources: vec!["*".into()],
            message: "允许？".into(),
        };
        let mut gate = PermissionGate::with_saved(vec![], vec![]);
        assert_eq!(gate.effect("shell", "anything"), PermissionEffect::Ask);
        assert_eq!(
            gate.reply_persist(&req, Reply::Always, &path).unwrap(),
            Decision::Allow
        );
        assert!(path.exists(), "always 应落盘");
        let loaded = load_saved(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].action, "shell");
        // 重新构造闸门（模拟重启/新会话）后规则仍生效
        let gate2 = PermissionGate::with_saved(vec![], loaded);
        assert_eq!(gate2.effect("shell", "rm -rf /"), PermissionEffect::Allow);
        // reject / once 不新增持久规则
        let mut gate3 = PermissionGate::with_saved(vec![], vec![]);
        assert_eq!(
            gate3.reply_persist(&req, Reply::Reject, &path).unwrap(),
            Decision::Deny
        );
        assert_eq!(
            gate3.reply_persist(&req, Reply::Once, &path).unwrap(),
            Decision::Allow
        );
        assert_eq!(load_saved(&path).len(), 1);
        // 损坏文件安全降级为空
        std::fs::write(&path, "not json").unwrap();
        assert!(load_saved(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gate_ask_reply_always_and_reject() {
        let mut gate = PermissionGate::new(default_rules());
        let req = match gate.ask("read", &[".env".into()], "读取 .env？") {
            Decision::Ask(r) => r,
            other => panic!("应询问，实际 {other:?}"),
        };
        assert_eq!(gate.reply(&req, Reply::Reject), Decision::Deny);
        let req2 = match gate.ask("read", &[".env".into()], "读取 .env？") {
            Decision::Ask(r) => r,
            other => panic!("应继续询问，实际 {other:?}"),
        };
        assert_eq!(gate.reply(&req2, Reply::Always), Decision::Allow);
        assert_eq!(gate.ask("read", &[".env".into()], "再读一次"), Decision::Allow);
        assert_eq!(gate.saved.len(), 1);
    }
}
