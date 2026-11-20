//! 权限系统（对齐 opencode `schema/permission.ts` + `core/permission.ts`）。
//!
//! 规则 `{action, resource, effect}`，**最后一条匹配优先**（last-match wins）。
//! 动作与资源都支持 `*` / `?` 通配；路径类动作会展开 `~` / `$HOME`。
//! 未匹配到任何规则时默认 `ask`（不静默放行）。

use serde::{Deserialize, Serialize};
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
pub fn evaluate_many(action: &str, resource: &str, rulesets: &[&Ruleset]) -> PermissionRule {
    for rules in rulesets.iter().rev() {
        if let Some(rule) = rules
            .iter()
            .rev()
            .find(|r| {
                wildcard_match(action, &r.action, false)
                    && wildcard_match(resource, &r.resource, false)
            })
        {
            return rule.clone();
        }
    }
    PermissionRule::new(action, "*", PermissionEffect::Ask)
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
}

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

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

    pub fn effect(&self, action: &str, resource: &str) -> PermissionEffect {
        evaluate_many(action, resource, &[&self.rules, &self.saved]).effect
    }

    pub fn ask(&self, action: &str, resources: &[String], message: &str) -> Decision {
        let primary = resources.first().map(String::as_str).unwrap_or("*");
        match self.effect(action, primary) {
            PermissionEffect::Allow => Decision::Allow,
            PermissionEffect::Deny => Decision::Deny,
            PermissionEffect::Ask => Decision::Ask(PermissionRequest {
                id: format!(
                    "per_{}_{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis(),
                    REQUEST_COUNTER.fetch_add(1, Ordering::SeqCst)
                ),
                action: action.to_owned(),
                resources: resources.to_vec(),
                message: message.to_owned(),
            }),
        }
    }

    /// 处理用户的批准回复；`always` 会持久化一条 allow 规则。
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
    fn expand_home_handles_tilde_and_dollar_home() {
        let home = std::path::Path::new("/home/lmz");
        assert_eq!(expand_home("~/secret", home), "/home/lmz/secret");
        assert_eq!(expand_home("$HOME/secret", home), "/home/lmz/secret");
        assert_eq!(expand_home("~", home), "/home/lmz");
        assert_eq!(expand_home("src/*.rs", home), "src/*.rs");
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
