//! 文件系统工具：read / write / edit / patch / glob / grep / file-diff。

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::{Tool, ToolContext, ToolResult, arg_opt_str, arg_str, object};

/// 文档 15 阶段 H：写后格式化（对齐 opencode `Formatter.file`）。
/// `ctx.formatters` 为空时不做事；结果作为 metadata 附加，不改变工具返回值语义。
fn format_written(paths: &[PathBuf], ctx: &ToolContext) -> serde_json::Value {
    if ctx.formatters.is_empty() {
        return serde_json::json!({ "formatted": [] });
    }
    let mut outcomes = Vec::new();
    for path in paths {
        for o in crate::formatter::format_file(path, &ctx.formatters, &ctx.workspace) {
            outcomes.push(serde_json::json!({
                "formatter": o.formatter,
                "path": o.path,
                "ok": o.ok,
                "detail": o.detail,
            }));
        }
    }
    serde_json::json!({ "formatted": outcomes })
}

// ---------------------------------------------------------------- read

pub struct ReadTool;

impl Tool for ReadTool {
    fn name(&self) -> &'static str {
        "read"
    }
    fn description(&self) -> &'static str {
        "读取文件内容（带行号，可指定 offset/limit）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "filePath": {"type": "string", "description": "文件路径（相对工作区或绝对路径）"},
                "path": {"type": "string"},
                "offset": {"type": "integer"},
                "limit": {"type": "integer"}
            }),
            &[],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let raw = args
            .get("filePath")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("read: 缺少 filePath"))?;
        let path = ctx.safe_path(raw)?;
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("读取 {} 失败", path.display()))?;
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as usize;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(2000) as usize;
        let mut out = String::new();
        for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
            out.push_str(&format!("{:>5}| {}\n", i + 1, line));
        }
        Ok(ToolResult::text(format!("read {}", path.display()), out))
    }
}

// ---------------------------------------------------------------- write

pub struct WriteTool;

impl Tool for WriteTool {
    fn name(&self) -> &'static str {
        "write"
    }
    fn description(&self) -> &'static str {
        "写入工作区文件（覆盖写，幂等；意图/完成记录由会话层负责）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "content": {"type": "string"},
                "filePath": {"type": "string"},
                "path": {"type": "string"},
                "intent_key": {"type": "string"}
            }),
            &["content"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        use jita_core::tools::{Tool as CoreTool, WriteFileTool};
        let content = arg_str(args, "content")?;
        let raw = args
            .get("filePath")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("write: 缺少 filePath"))?;
        let dest = ctx.safe_path(raw)?;
        let rel = dest
            .strip_prefix(&ctx.workspace)
            .unwrap_or(&dest)
            .to_string_lossy()
            .to_string();
        let key = arg_opt_str(args, "intent_key", "?");
        // 文档 15 阶段 K：external_directory 已获批准（safe_path 只会在此情况下
        // 放行工作区外的绝对路径）。WriteFileTool 强制相对路径 + effects.log 计数，
        // 对外部路径不适用，直接写目标文件。M0 的工作区内脚本验收不受影响。
        let external = dest.is_absolute() && !dest.starts_with(&ctx.workspace);
        let result = if external {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dest, content)?;
            json!({ "path": dest.display().to_string(), "bytes": content.len(), "external": true })
        } else {
            WriteFileTool.execute(
                &json!({"path": rel, "content": content, "intent_key": key}),
                &ctx.workspace,
            )?
        };
        let mut out = result.clone();
        if let Some(obj) = out.as_object_mut() {
            obj.insert("formatted".into(), format_written(&[dest], ctx));
        }
        Ok(ToolResult::json(
            format!("write {rel}"),
            out,
            format!("已写入 {rel}（{} 字节）", content.len()),
        ))
    }
}

// ---------------------------------------------------------------- edit

pub struct EditTool;

impl Tool for EditTool {
    fn name(&self) -> &'static str {
        "edit"
    }
    fn description(&self) -> &'static str {
        "精确替换文件中的字符串（oldString 必须唯一，除非 replaceAll）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "filePath": {"type": "string"},
                "path": {"type": "string"},
                "oldString": {"type": "string"},
                "newString": {"type": "string"},
                "replaceAll": {"type": "boolean"}
            }),
            &["oldString", "newString"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let raw = args
            .get("filePath")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("edit: 缺少 filePath"))?;
        let path = ctx.safe_path(raw)?;
        let old = arg_str(args, "oldString")?;
        let new = arg_str(args, "newString")?;
        let replace_all = args
            .get("replaceAll")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("读取 {} 失败", path.display()))?;
        let count = text.matches(old).count();
        anyhow::ensure!(count > 0, "edit: 未找到 oldString");
        anyhow::ensure!(
            replace_all || count == 1,
            "edit: oldString 出现 {count} 次，需设置 replaceAll 或给出更精确的上下文"
        );
        let updated = if replace_all {
            text.replace(old, new)
        } else {
            text.replacen(old, new, 1)
        };
        std::fs::write(&path, &updated)?;
        Ok(ToolResult::json(
            format!("edit {}", path.display()),
            json!({
                "replacements": count,
                "path": raw,
                "formatted": format_written(&[path], ctx),
            }),
            format!("已替换 {count} 处"),
        ))
    }
}

// ---------------------------------------------------------------- patch

pub struct PatchTool;

/// opencode 风格的补丁格式：`*** Begin Patch` / `*** Update File: x` / `@@` / `-`/`+` / `*** End Patch`。
pub fn apply_patch(patch: &str, workspace: &Path) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    let mut current: Option<PathBuf> = None;
    let mut hunks: Vec<(String, String)> = Vec::new();
    let mut pending_minus: Vec<String> = Vec::new();
    let mut pending_plus: Vec<String> = Vec::new();

    let flush = |current: &Option<PathBuf>, hunks: &mut Vec<(String, String)>, workspace: &Path, changed: &mut Vec<String>| -> Result<()> {
        if let Some(path) = current {
            let full = if path.is_absolute() {
                path.clone()
            } else {
                workspace.join(path)
            };
            let mut text = std::fs::read_to_string(&full)
                .with_context(|| format!("patch: 读取 {} 失败", full.display()))?;
            for (old, new) in hunks.iter() {
                if !old.is_empty() && !text.contains(old) {
                    bail!("patch: {} 中找不到待替换内容", full.display());
                }
                text = if old.is_empty() {
                    format!("{text}{new}")
                } else {
                    text.replacen(old, new, 1)
                };
            }
            std::fs::write(&full, &text)?;
            changed.push(full.display().to_string());
        }
        hunks.clear();
        Ok(())
    };

    for line in patch.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with("*** Begin Patch") {
            continue;
        }
        if line.starts_with("*** End Patch") {
            flush_hunk(&mut pending_minus, &mut pending_plus, &mut hunks);
            flush(&current, &mut hunks, workspace, &mut changed)?;
            current = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Update File:") {
            flush_hunk(&mut pending_minus, &mut pending_plus, &mut hunks);
            flush(&current, &mut hunks, workspace, &mut changed)?;
            current = Some(PathBuf::from(rest.trim()));
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Add File:") {
            flush_hunk(&mut pending_minus, &mut pending_plus, &mut hunks);
            flush(&current, &mut hunks, workspace, &mut changed)?;
            let path = PathBuf::from(rest.trim());
            let full = workspace.join(&path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&full, "")?;
            current = Some(path);
            continue;
        }
        if line.starts_with("*** Delete File:") {
            flush_hunk(&mut pending_minus, &mut pending_plus, &mut hunks);
            flush(&current, &mut hunks, workspace, &mut changed)?;
            let path = PathBuf::from(line.trim_start_matches("*** Delete File:").trim());
            let full = workspace.join(&path);
            let _ = std::fs::remove_file(&full);
            changed.push(full.display().to_string());
            continue;
        }
        if line.starts_with("@@") {
            flush_hunk(&mut pending_minus, &mut pending_plus, &mut hunks);
            continue;
        }
        if let Some(rest) = line.strip_prefix('-') {
            pending_minus.push(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix('+') {
            pending_plus.push(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix(' ') {
            // 上下文行：并入两侧，保证唯一匹配
            pending_minus.push(rest.to_owned());
            pending_plus.push(rest.to_owned());
        }
    }
    flush_hunk(&mut pending_minus, &mut pending_plus, &mut hunks);
    flush(&current, &mut hunks, workspace, &mut changed)?;
    Ok(changed)
}

fn flush_hunk(minus: &mut Vec<String>, plus: &mut Vec<String>, hunks: &mut Vec<(String, String)>) {
    if minus.is_empty() && plus.is_empty() {
        return;
    }
    let old = minus.join("\n");
    let new = plus.join("\n");
    hunks.push((old, new));
    minus.clear();
    plus.clear();
}

impl Tool for PatchTool {
    fn name(&self) -> &'static str {
        "patch"
    }
    fn description(&self) -> &'static str {
        "应用 *** Begin Patch 格式的多文件补丁"
    }
    fn parameters(&self) -> Value {
        object(json!({ "patch": {"type": "string"} }), &["patch"])
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let patch = arg_str(args, "patch")?;
        let changed = apply_patch(patch, &ctx.workspace)?;
        let paths: Vec<PathBuf> = changed
            .iter()
            .map(|rel| ctx.workspace.join(rel))
            .collect();
        Ok(ToolResult::json(
            "patch",
            json!({ "changed": changed, "formatted": format_written(&paths, ctx) }),
            format!("已修改 {} 个文件", changed.len()),
        ))
    }
}

// ---------------------------------------------------------------- glob

pub struct GlobTool;

impl Tool for GlobTool {
    fn name(&self) -> &'static str {
        "glob"
    }
    fn description(&self) -> &'static str {
        "按 glob 模式查找文件（如 src/**/*.rs）"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "pattern": {"type": "string"},
                "path": {"type": "string"}
            }),
            &["pattern"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let pattern = arg_str(args, "pattern")?;
        let base = match args.get("path").and_then(Value::as_str) {
            Some(p) => ctx.safe_path(p)?,
            None => ctx.workspace.clone(),
        };
        let matcher = glob::Pattern::new(pattern).context("glob 模式非法")?;
        let mut found = Vec::new();
        for entry in walkdir::WalkDir::new(&base)
            .follow_links(false)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry.path().strip_prefix(&base).unwrap_or(entry.path());
            if matcher.matches_path(rel) || matcher.matches_path(entry.path()) {
                found.push(entry.path().display().to_string());
                if found.len() >= 200 {
                    break;
                }
            }
        }
        found.sort();
        Ok(ToolResult::json(
            "glob",
            json!({ "files": found, "count": found.len() }),
            if found.is_empty() {
                "没有匹配的文件".into()
            } else {
                found.join("\n")
            },
        ))
    }
}

// ---------------------------------------------------------------- grep

pub struct GrepTool;

impl Tool for GrepTool {
    fn name(&self) -> &'static str {
        "grep"
    }
    fn description(&self) -> &'static str {
        "用正则搜索工作区文件内容"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "pattern": {"type": "string"},
                "path": {"type": "string"},
                "include": {"type": "string"}
            }),
            &["pattern"],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let pattern = arg_str(args, "pattern")?;
        let re = regex::Regex::new(pattern).context("grep 正则非法")?;
        let include = args.get("include").and_then(Value::as_str).unwrap_or("*");
        let include_pattern = glob::Pattern::new(include).unwrap_or_else(|_| glob::Pattern::new("*").unwrap());
        let base = match args.get("path").and_then(Value::as_str) {
            Some(p) => ctx.safe_path(p)?,
            None => ctx.workspace.clone(),
        };
        let mut hits = Vec::new();
        for entry in walkdir::WalkDir::new(&base)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                name != ".git" && name != "target" && name != "node_modules"
            })
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry.path().strip_prefix(&base).unwrap_or(entry.path());
            if !include_pattern.matches_path(rel) && include != "*" {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            for (i, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    hits.push(format!("{}:{}: {}", entry.path().display(), i + 1, line.trim()));
                    if hits.len() >= 100 {
                        break;
                    }
                }
            }
            if hits.len() >= 100 {
                break;
            }
        }
        Ok(ToolResult::json(
            "grep",
            json!({ "matches": hits, "count": hits.len() }),
            if hits.is_empty() {
                "没有匹配".into()
            } else {
                hits.join("\n")
            },
        ))
    }
}

// ---------------------------------------------------------------- file-diff

pub struct FileDiffTool;

/// 简易 unified diff（按行比对，标注 +/-；用于 file-diff 工具与补丁预览）。
pub fn unified_diff(old: &str, new: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut out = String::new();
    let max = old_lines.len().max(new_lines.len());
    for i in 0..max {
        match (old_lines.get(i), new_lines.get(i)) {
            (Some(a), Some(b)) if a == b => out.push_str(&format!("  {a}\n")),
            (Some(a), Some(b)) => {
                out.push_str(&format!("-{a}\n"));
                out.push_str(&format!("+{b}\n"));
            }
            (Some(a), None) => out.push_str(&format!("-{a}\n")),
            (None, Some(b)) => out.push_str(&format!("+{b}\n")),
            _ => {}
        }
    }
    out
}

impl Tool for FileDiffTool {
    fn name(&self) -> &'static str {
        "file-diff"
    }
    fn description(&self) -> &'static str {
        "对比两段文本或文件与基线的差异"
    }
    fn parameters(&self) -> Value {
        object(
            json!({
                "path": {"type": "string"},
                "old": {"type": "string"},
                "new": {"type": "string"}
            }),
            &[],
        )
    }
    fn execute(&self, args: &Value, ctx: &ToolContext) -> Result<ToolResult> {
        let (old, new) = if let (Some(old), Some(new)) =
            (args.get("old").and_then(Value::as_str), args.get("new").and_then(Value::as_str))
        {
            (old.to_owned(), new.to_owned())
        } else {
            let raw = arg_str(args, "path")?;
            let path = ctx.safe_path(raw)?;
            let new = std::fs::read_to_string(&path)
                .with_context(|| format!("读取 {} 失败", path.display()))?;
            // 基线：git HEAD 中的版本（若不是 git 仓库则为空）
            let old = std::process::Command::new("git")
                .args(["show", &format!("HEAD:{}", raw)])
                .current_dir(&ctx.workspace)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            (old, new)
        };
        let diff = unified_diff(&old, &new);
        Ok(ToolResult::json(
            "file-diff",
            json!({ "diff": diff, "changed": old != new }),
            diff,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> (ToolContext, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "jita-fs-tool-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (ToolContext::new(dir.clone()), dir)
    }

    #[test]
    fn write_read_edit_patch_roundtrip() {
        let (ctx, dir) = ctx();
        let reg = super::super::Registry::all();
        reg.execute(
            "write",
            &json!({"path": "a.txt", "content": "hello\nworld\n", "intent_key": "r1"}),
            &ctx,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "hello\nworld\n");
        // effects.log 仍按 jita 语义记录
        assert!(dir.join("effects.log").exists());

        let read = reg.execute("read", &json!({"filePath": "a.txt"}), &ctx).unwrap();
        assert!(read.output.contains("hello"));
        assert!(read.output.contains("1|"));

        reg.execute(
            "edit",
            &json!({"filePath": "a.txt", "oldString": "world", "newString": "rust"}),
            &ctx,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "hello\nrust\n");

        let patch = "*** Begin Patch\n*** Update File: a.txt\n@@\n-rust\n+patched\n*** End Patch";
        reg.execute("patch", &json!({ "patch": patch }), &ctx).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "hello\npatched\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn glob_grep_and_diff() {
        let (ctx, dir) = ctx();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\nfn helper() {}\n").unwrap();
        let reg = super::super::Registry::all();
        let g = reg.execute("glob", &json!({"pattern": "**/*.rs"}), &ctx).unwrap();
        assert!(g.output.contains("main.rs"));
        let r = reg.execute("grep", &json!({"pattern": "fn (main|helper)"}), &ctx).unwrap();
        assert!(r.output.contains("main.rs"));
        let d = reg
            .execute(
                "file-diff",
                &json!({"old": "a\nb\n", "new": "a\nc\n"}),
                &ctx,
            )
            .unwrap();
        assert!(d.output.contains("-b"));
        assert!(d.output.contains("+c"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_escape_is_rejected() {
        let (ctx, dir) = ctx();
        let reg = super::super::Registry::all();
        assert!(reg
            .execute("write", &json!({"path": "../escape", "content": "x"}), &ctx)
            .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_file_alias_keeps_existing_semantics() {
        let (ctx, dir) = ctx();
        let reg = super::super::Registry::all();
        reg.execute(
            "write_file",
            &json!({"path": "b.txt", "content": "hi", "intent_key": "call-1"}),
            &ctx,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "hi");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_runs_configured_formatter_and_reports_outcome() {
        let (mut ctx, dir) = ctx();
        // 用一个必然存在、行为确定的命令模拟格式化器：追加一行到 .fmt 文件
        let marker = dir.join("marker.sh");
        std::fs::write(
            &marker,
            "#!/bin/sh\nprintf 'FORMATTED\\n' >> \"$1\"\n",
        )
        .unwrap();
        ctx.formatters = std::sync::Arc::new(vec![crate::config::FormatterSpec {
            name: "marker".into(),
            extensions: vec![".fmt".into()],
            command: vec!["sh".into(), marker.display().to_string(), "$FILE".into()],
            ..Default::default()
        }]);
        let reg = super::super::Registry::all();
        let r = reg
            .execute(
                "write",
                &json!({"path": "a.fmt", "content": "x\n", "intent_key": "call-2"}),
                &ctx,
            )
            .unwrap();
        // 格式化器命令真的跑过（追加了标记行）
        let after = std::fs::read_to_string(dir.join("a.fmt")).unwrap();
        assert!(after.contains("FORMATTED"), "格式化器应就地修改文件：{after:?}");
        // 结果里带上 formatted outcome
        assert!(r.structured["formatted"]["formatted"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["ok"] == true), "应报告格式化结果：{}", r.structured);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
