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

/// 命令發現目錄（對齊 opencode `core/config/plugin/command.ts` 的
/// `{command,commands}/**/*.md`）。
pub const COMMAND_DIRS: [&str; 2] = ["command", "commands"];

pub fn discover(roots: &[PathBuf]) -> Result<Vec<Command>> {
    let mut out = Vec::new();
    for root in roots {
        for sub in COMMAND_DIRS {
            let dir = root.join(sub);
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
                // 解碼失敗告警（對齊 opencode decode 失敗跳過）
                match load_command(&name, &content) {
                    Ok(cmd) => out.push(cmd),
                    Err(e) => eprintln!("命令 {} 解析失敗（已跳過）：{e}", entry.path().display()),
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    Ok(out)
}

/// 扫描模板里的位置占位符编号（`$1`…`$99`），多位数字完整读取，`$10` 不会被当成 `$1`。
fn positional_placeholders(template: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut rest = template;
    while let Some(pos) = rest.find('$') {
        let after = &rest[pos + 1..];
        if after.starts_with("ARGUMENTS") {
            rest = &after["ARGUMENTS".len()..];
            continue;
        }
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<usize>() {
            if n >= 1 {
                out.push(n);
                rest = &after[digits.len()..];
                continue;
            }
        }
        rest = after;
    }
    out
}

/// 单次扫描展开模板：`$ARGUMENTS` 全量、`$N` 位置参数（最大编号吞并剩余参数）。
fn expand_template(
    template: &str,
    arguments: &str,
    parts: &[&str],
    last: Option<usize>,
) -> String {
    let value_for = |n: usize| -> String {
        if Some(n) == last {
            if n >= 1 && n <= parts.len() {
                parts[n - 1..].join(" ")
            } else {
                String::new()
            }
        } else {
            parts.get(n.wrapping_sub(1)).copied().unwrap_or("").to_owned()
        }
    };
    let mut out = String::new();
    let mut rest = template;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]); // '$' 是 ASCII，其前必为完整 UTF-8 边界
        let after = &rest[pos + 1..];
        if after.starts_with("ARGUMENTS") {
            out.push_str(arguments);
            rest = &after["ARGUMENTS".len()..];
            continue;
        }
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<usize>() {
            if n >= 1 {
                out.push_str(&value_for(n));
                rest = &after[digits.len()..];
                continue;
            }
        }
        out.push('$');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// 渲染模板：`$ARGUMENTS` / `$1`… / !`cmd` / @file。
/// `shell_override` 對齊 opencode 的 `config.shell` 選擇；None = 默認 sh。
pub fn render_with_shell(
    command: &Command,
    arguments: &str,
    project: &Path,
    shell_override: Option<&str>,
) -> Result<String> {
    // 文档 15 阶段 M：对齐 opencode `core/config/plugin/command.ts:177-191`：
    // - `$ARGUMENTS` 全量替换；
    // - `$1..$N` 位置参数，且**最后一个占位符吞并剩余参数**（如 `$1 $2` +
    //   "a b c d" → `$1=a`、`$2="b c d"`）；
    // - 模板无任何占位符且有输入时，自动把 input 追加到模板末尾。
    let parts: Vec<&str> = arguments.split_whitespace().collect();
    // 文档 15 阶段 M：先扫出全部位置占位符编号（多位数字不被 `$1` 前缀误判），
    // 最大编号即「吞并剩余参数」的最后一个占位符；再单次扫描展开模板，
    // 避免 `$1` 的 replace 破坏 `$10`、也避免参数值里含 `$N` 被二次展开。
    let positions = positional_placeholders(&command.template);
    let last = positions.iter().copied().max();
    let had_placeholder = command.template.contains("$ARGUMENTS") || !positions.is_empty();
    let mut text = expand_template(&command.template, arguments, &parts, last);
    if !had_placeholder && !arguments.is_empty() {
        text.push_str("\n\n");
        text.push_str(arguments);
    }
    // !`shell command`
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("!`") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('`') {
            let cmd = &after[..end];
            // 文档 15 阶段 Q：按 config.shell 选 shell（默认 sh），并 combine
            // stdout+stderr（对齐 opencode command.ts 的 combineOutput）。
            let shell = shell_override.unwrap_or("sh");
            let result = std::process::Command::new(shell)
                .arg("-c")
                .arg(cmd)
                .current_dir(project)
                .output()
                .with_context(|| format!("命令模板执行失败：{cmd}"))?;
            out.push_str(&String::from_utf8_lossy(&result.stdout));
            out.push_str(&String::from_utf8_lossy(&result.stderr));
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

/// 保持原有 `render(command, arguments, project)` 簽名（零回歸）。
pub fn render(command: &Command, arguments: &str, project: &Path) -> Result<String> {
    render_with_shell(command, arguments, project, None)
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
    fn last_positional_placeholder_swallows_remaining_arguments() {
        let dir = std::env::temp_dir();
        let cmd = Command {
            name: "t".into(), description: String::new(), agent: None, model: None,
            template: "A=$1 B=$2 END".into(), subagent: false,
        };
        // 最后一个占位符 $2 吞并 "b c d"
        let out = render(&cmd, "a b c d", &dir).unwrap();
        assert_eq!(out, "A=a B=b c d END");
    }

    #[test]
    fn no_placeholder_appends_input_to_template() {
        let dir = std::env::temp_dir();
        let cmd = Command {
            name: "t".into(), description: String::new(), agent: None, model: None,
            template: "Review the code.".into(), subagent: false,
        };
        assert_eq!(
            render(&cmd, "focus on src/main.rs", &dir).unwrap(),
            "Review the code.\n\nfocus on src/main.rs"
        );
        // 无输入时模板保持原样
        assert_eq!(render(&cmd, "", &dir).unwrap(), "Review the code.");
    }

    #[test]
    fn multi_digit_placeholder_not_broken_by_dollar_one() {
        let dir = std::env::temp_dir();
        let cmd = Command {
            name: "t".into(), description: String::new(), agent: None, model: None,
            template: "X=$1 Y=$10 Z=$2".into(), subagent: false,
        };
        let out = render(&cmd, "a b c d e f g h i j k", &dir).unwrap();
        // $1=a、$10=j、$2 是最大编号？不：$10 更大，$10 吞并 "j k"
        assert!(out.contains("X=a"), "{out}");
        assert!(out.contains("Y=j k"), "{out}");
        assert!(out.contains("Z=b"), "{out}");
        assert_eq!(positional_placeholders("$1 and $10 and $2"), vec![1, 10, 2]);
    }

    #[test]
    fn discover_commands_from_both_command_and_commands_dirs() {
        let root = std::env::temp_dir().join(format!("jita-cmd-both-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("command")).unwrap();
        std::fs::create_dir_all(root.join("commands")).unwrap();
        std::fs::write(root.join("command/one.md"), "One $ARGUMENTS").unwrap();
        std::fs::write(root.join("commands/two.md"), "Two $ARGUMENTS").unwrap();
        let cmds = discover(&[root.clone()]).unwrap();
        let names: Vec<&str> = cmds.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains(&"one"), "command/ 應發現：{names:?}");
        assert!(names.contains(&"two"), "commands/ 應發現：{names:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shell_override_and_combine_stdout_stderr() {
        let dir = std::env::temp_dir().join(format!("jita-cmd-shell-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cmd = Command {
            name: "t".into(), description: String::new(), agent: None, model: None,
            template: "OUT=!`echo HELLO; echo WORLD 1>&2`".into(), subagent: false,
        };
        // combineOutput：stdout 與 stderr 都進結果
        let out = render_with_shell(&cmd, "", &dir, Some("bash")).unwrap();
        assert!(out.contains("HELLO"), "stdout 應合併：{out}");
        assert!(out.contains("WORLD"), "stderr 應合併：{out}");
        // 默認 sh 仍可用（零回歸）
        let out2 = render(&cmd, "", &dir).unwrap();
        assert!(out2.contains("HELLO") && out2.contains("WORLD"));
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
