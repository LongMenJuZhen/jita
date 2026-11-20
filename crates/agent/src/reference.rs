//! `@` 引用（对齐 opencode `core/reference.ts` / 消息里的 @file、@agent、@skill）。

use anyhow::Result;
use std::path::{Path, PathBuf};

use crate::definition::AgentRegistry;
use crate::tools::SkillInfo;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReferenceKind {
    File(PathBuf),
    Dir(PathBuf),
    Agent(String),
    Skill(String),
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub token: String,
    pub kind: ReferenceKind,
}

/// 扫描 `@token`；跳过 email 里的 `@`（前面是字母数字）。
pub fn parse(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '@' && (i == 0 || !chars[i - 1].is_ascii_alphanumeric()) {
            let mut j = i + 1;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric()
                    || matches!(chars[j], '/' | '.' | '_' | '-' | ':'))
            {
                j += 1;
            }
            if j > i + 1 {
                out.push(chars[i + 1..j].iter().collect());
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

pub fn classify(
    token: &str,
    project: &Path,
    registry: &AgentRegistry,
    skills: &[SkillInfo],
) -> ReferenceKind {
    let path = PathBuf::from(token);
    let full = if path.is_absolute() {
        path.clone()
    } else {
        project.join(&path)
    };
    if full.is_file() {
        return ReferenceKind::File(full);
    }
    if full.is_dir() {
        return ReferenceKind::Dir(full);
    }
    let bare = token.trim_start_matches("agent:").trim_start_matches("skill:");
    if token.starts_with("agent:") || registry.get(bare).is_some() {
        return ReferenceKind::Agent(bare.to_owned());
    }
    if token.starts_with("skill:") || skills.iter().any(|s| s.id == bare || s.name == bare) {
        return ReferenceKind::Skill(bare.to_owned());
    }
    ReferenceKind::Unknown(token.to_owned())
}

pub fn references(
    text: &str,
    project: &Path,
    registry: &AgentRegistry,
    skills: &[SkillInfo],
) -> Vec<Reference> {
    parse(text)
        .into_iter()
        .map(|token| Reference {
            kind: classify(&token, project, registry, skills),
            token,
        })
        .collect()
}

/// 把 `@file` / `@dir` / `@agent` / `@skill` 展开成模型可见的上下文。
pub fn expand(
    text: &str,
    project: &Path,
    registry: &AgentRegistry,
    skills: &[SkillInfo],
) -> Result<String> {
    let mut out = text.to_owned();
    for r in references(text, project, registry, skills) {
        let needle = format!("@{}", r.token);
        let replacement = match r.kind {
            ReferenceKind::File(path) => {
                let content = std::fs::read_to_string(&path).unwrap_or_default();
                let content: String = content.chars().take(20_000).collect();
                format!(
                    "<file path=\"{}\">\n{}\n</file>",
                    r.token,
                    content
                )
            }
            ReferenceKind::Dir(path) => {
                let mut files = Vec::new();
                if let Ok(entries) = std::fs::read_dir(&path) {
                    for e in entries.flatten() {
                        files.push(e.file_name().to_string_lossy().to_string());
                        if files.len() >= 100 {
                            break;
                        }
                    }
                }
                files.sort();
                format!("<directory path=\"{}\">\n{}\n</directory>", r.token, files.join("\n"))
            }
            ReferenceKind::Agent(id) => {
                let desc = registry
                    .get(&id)
                    .map(|a| a.description.clone())
                    .unwrap_or_default();
                format!("[agent:{id} — {desc}]")
            }
            ReferenceKind::Skill(name) => {
                let content = skills
                    .iter()
                    .find(|s| s.id == name || s.name == name)
                    .map(|s| s.content.clone())
                    .unwrap_or_default();
                format!("<skill name=\"{name}\">\n{}\n</skill>", content.trim())
            }
            ReferenceKind::Unknown(_) => needle.clone(),
        };
        if replacement != needle {
            out = out.replacen(&needle, &replacement, 1);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_skips_email_at_sign() {
        assert_eq!(parse("@src/main.rs and @general"), vec!["src/main.rs", "general"]);
        assert!(parse("mail me at a@b.com").is_empty());
    }

    #[test]
    fn expand_files_dirs_agents_and_skills() {
        let root = std::env::temp_dir().join(format!("jita-ref-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "fn main() {}").unwrap();
        let reg = AgentRegistry::builtins();
        let skills = vec![SkillInfo {
            id: "review".into(),
            name: "Review".into(),
            description: "review code".into(),
            content: "Look at the diff".into(),
            path: root.clone(),
        }];
        let out = expand(
            "Look at @src/a.rs, @src, hand to @general, use @skill:review",
            &root,
            &reg,
            &skills,
        )
        .unwrap();
        assert!(out.contains("<file path=\"src/a.rs\">"));
        assert!(out.contains("fn main()"));
        assert!(out.contains("<directory path=\"src\">"));
        assert!(out.contains("[agent:general"));
        assert!(out.contains("<skill name=\"review\">"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
