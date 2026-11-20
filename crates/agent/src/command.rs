//! 自定义命令（对齐 opencode `core/config/plugin/command.ts` /
//! `schema/config/command.ts`）。
//! markdown frontmatter：`description` / `agent` / `model` / `template` /
//! `subagent` / `subtask`；正文即模板，支持 `$ARGUMENTS`、`$1`…、`!`shell`、@file。

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::definition::split_frontmatter;

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub name: String,
    pub description: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub template: String,
    pub subagent: bool,
}

pub fn load_command(name: &str, content: &str) -> Result<Command> {
    let (fm, body) = split_frontmatter(content);
    let get = |key: &str| -> Option<String> {
        fm.get(key)
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let template = get("template").unwrap_or_else(|| body.clone());
    anyhow::ensure!(!template.is_empty(), "command {name}: template 为空");
    Ok(Command {
        name: name.to_owned(),
        description: get("description").unwrap_or_default(),
        agent: get("agent"),
        model: get("model"),
        template,
        subagent: fm
            .get("subagent")
            .or_else(|| fm.get("subtask"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

pub fn discover(roots: &[PathBuf]) -> Result<Vec<Command>> {
    let mut out = Vec::new();
    for root in roots {
        let dir = root.join("command");
        if !dir.exists() {
            continue;
        }
        for entry in walkdir::WalkDir::new(&dir)
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.path().extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let rel = entry.path().strip_prefix(&dir).unwrap_or(entry.path());
            let name = rel.with_extension("").to_string_lossy().replace('\\', "/");
            let content = std::fs::read_to_string(entry.path())?;
            if let Ok(cmd) = load_command(&name, &content) {
                out.push(cmd);
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// 渲染模板：`$ARGUMENTS` / `$1`… / !`cmd` / @file。
pub fn render(command: &Command, arguments: &str, project: &Path) -> Result<String> {
    let mut text = command.template.replace("$ARGUMENTS", arguments);
    for (i, part) in arguments.split_whitespace().enumerate().take(9) {
        text = text.replace(&format!("${}", i + 1), part);
    }
    // !`shell command`
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("!`") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('`') {
            let cmd = &after[..end];
            let result = std::process::Command::new("sh")
                .arg("-c")
                .arg(cmd)
                .current_dir(project)
                .output()
                .with_context(|| format!("命令模板执行失败：{cmd}"))?;
            out.push_str(&String::from_utf8_lossy(&result.stdout));
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    // @file 展开（只做文件引用，agent/skill 由上层处理）
    for token in crate::reference::parse(&out) {
        let path = project.join(&token);
        if path.is_file() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                out = out.replacen(
                    &format!("@{token}"),
                    &format!("<file path=\"{token}\">\n{content}\n</file>"),
                    1,
                );
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_command_frontmatter_and_body_template() {
        let cmd = load_command(
            "review",
            "---\ndescription: Review a diff\nagent: explore\nsubagent: true\n---\nPlease review $ARGUMENTS",
        )
        .unwrap();
        assert_eq!(cmd.description, "Review a diff");
        assert_eq!(cmd.agent.as_deref(), Some("explore"));
        assert!(cmd.subagent);
        assert!(cmd.template.contains("$ARGUMENTS"));
    }

    #[test]
    fn render_expands_arguments_shell_and_files() {
        let dir = std::env::temp_dir().join(format!("jita-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "FILE CONTENT").unwrap();
        let cmd = Command {
            name: "demo".into(),
            description: String::new(),
            agent: None,
            model: None,
            template: "First=$1 Args=$ARGUMENTS Shell=!`echo OK` File=@a.txt".into(),
            subagent: false,
        };
        let out = render(&cmd, "one two", &dir).unwrap();
        assert!(out.contains("First=one"));
        assert!(out.contains("Args=one two"));
        assert!(out.contains("Shell=OK"));
        assert!(out.contains("FILE CONTENT"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_commands_from_directory() {
        let root = std::env::temp_dir().join(format!("jita-cmd-disc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("command")).unwrap();
        std::fs::write(root.join("command/hello.md"), "Say hello to $ARGUMENTS").unwrap();
        let cmds = discover(&[root.clone()]).unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].name, "hello");
        let _ = std::fs::remove_dir_all(&root);
    }
}
