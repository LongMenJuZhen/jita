//! 写后格式化（文档 15 阶段 H）。
//!
//! 按扩展名匹配格式化器，`$FILE` 替换成绝对路径；命令必须存在于 PATH。
//! 格式化失败不改变工具结果（opencode 也是记录后继续）——真相仍在会话日志。

use std::path::Path;
use std::process::Command;

use crate::config::FormatterSpec;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatOutcome {
    pub formatter: String,
    pub path: String,
    pub ok: bool,
    pub detail: String,
}

/// 内置格式化器只保留最常用的几种；命令存在即用，不做项目配置探测。
fn spec(name: &str, ext: &[&str], command: &[&str]) -> FormatterSpec {
    FormatterSpec {
        name: name.to_owned(),
        extensions: ext.iter().map(|s| s.to_string()).collect(),
        command: command.iter().map(|s| s.to_string()).collect(),
        disabled: false,
    }
}

pub fn builtins() -> Vec<FormatterSpec> {
    let web = &[
        ".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts", ".html", ".htm",
        ".css", ".scss", ".sass", ".less", ".vue", ".svelte", ".json", ".jsonc", ".yaml",
        ".yml", ".toml", ".xml", ".md", ".mdx", ".graphql", ".gql",
    ];
    vec![
        spec("gofmt", &[".go"], &["gofmt", "-w", "$FILE"]),
        spec("prettier", web, &["prettier", "--write", "$FILE"]),
        spec("ruff", &[".py", ".pyi"], &["ruff", "format", "$FILE"]),
        spec("rustfmt", &[".rs"], &["rustfmt", "$FILE"]),
    ]
}

/// 命令是否存在：含 `/` 的路径（如 `./node_modules/.bin/prettier`）相对 workspace 判断。
fn command_exists(bin: &str, workspace: &Path) -> bool {
    if bin.contains('/') {
        workspace.join(bin).is_file()
    } else {
        which(bin)
    }
}

/// 在 PATH 里找可执行文件（对齐 opencode `util/which.ts`）。
pub fn which(name: &str) -> bool {
    if name.contains('/') {
        return Path::new(name).is_file();
    }
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .any(|dir| dir.join(name).is_file())
        })
        .unwrap_or(false)
}

/// 对一个文件跑所有匹配的、已启用的、命令存在的格式化器。
pub fn format_file(path: &Path, specs: &[FormatterSpec], workspace: &Path) -> Vec<FormatOutcome> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace.join(path)
    };
    let mut out = Vec::new();
    for spec in specs {
        if spec.disabled
            || !spec.extensions.iter().any(|e| e == &ext)
            || spec.command.is_empty()
            || !command_exists(&spec.command[0], workspace)
        {
            continue;
        }
        let args: Vec<String> = spec
            .command
            .iter()
            .skip(1)
            .map(|a| a.replace("$FILE", &absolute.to_string_lossy()))
            .collect();
        let result = Command::new(&spec.command[0])
            .args(&args)
            .current_dir(workspace)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let (ok, detail) = match result {
            Ok(s) if s.success() => (true, "ok".into()),
            Ok(s) => (false, format!("退出码 {}", s.code().unwrap_or(-1))),
            Err(e) => (false, e.to_string()),
        };
        out.push(FormatOutcome {
            formatter: spec.name.clone(),
            path: absolute.to_string_lossy().to_string(),
            ok,
            detail,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_cover_common_extensions_and_dedupe_specs() {
        let specs = builtins();
        assert_eq!(specs.len(), 4);
        assert!(specs.iter().any(|s| s.name == "rustfmt" && s.extensions.contains(&".rs".to_owned())));
        assert!(specs.iter().any(|s| s.name == "gofmt" && s.command.contains(&"-w".to_owned())));
        assert!(specs.iter().all(|s| s.command.iter().any(|a| a == "$FILE")));
    }

    #[test]
    fn format_file_runs_a_real_formatter_and_skips_unmatched() {
        let dir = std::env::temp_dir().join(format!("jita-fmt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.rs");
        // 故意写得不符合 rustfmt，若 rustfmt 存在应被就地格式化
        std::fs::write(&file, "fn  main( ){let x=1;}\n").unwrap();
        let specs = vec![FormatterSpec {
            name: "rustfmt".into(),
            extensions: vec![".rs".into()],
            command: vec!["rustfmt".into(), "$FILE".into()],
            ..Default::default()
        }];
        let outcomes = format_file(&file, &specs, &dir);
        if which("rustfmt") {
            assert_eq!(outcomes.len(), 1);
            assert!(outcomes[0].ok, "{:?}", outcomes[0]);
            let after = std::fs::read_to_string(&file).unwrap();
            assert!(after.contains("fn main()"), "rustfmt 应就地格式化：{after:?}");
        } else {
            assert!(outcomes.is_empty(), "命令不存在应跳过");
        }
        // 扩展名不匹配不执行
        let txt = dir.join("b.txt");
        std::fs::write(&txt, "x").unwrap();
        assert!(format_file(&txt, &specs, &dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disabled_or_missing_command_is_skipped() {
        let dir = std::env::temp_dir().join(format!("jita-fmt-skip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.rs");
        std::fs::write(&file, "x").unwrap();
        let specs = vec![FormatterSpec {
            name: "nope".into(),
            extensions: vec![".rs".into()],
            command: vec!["definitely-not-a-real-formatter-xyz".into(), "$FILE".into()],
            ..Default::default()
        }];
        assert!(format_file(&file, &specs, &dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
