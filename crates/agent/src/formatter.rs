//! 写后格式化（文档 15 阶段 H，对齐 opencode `core/formatter.ts` /
//! `core/formatter/builtins.ts`）。
//!
//! 按扩展名匹配格式化器，`$FILE` 替换成绝对路径；命令必须存在于 PATH。
//! 格式化失败不改变工具结果（opencode 也是记录后继续）——真相仍在会话日志。

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{FormatterEnable, FormatterSpec};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatOutcome {
    pub formatter: String,
    pub path: String,
    pub ok: bool,
    pub detail: String,
}

/// 内置格式化器（文档 15 阶段 N，精确对齐 opencode
/// `core/formatter/builtins.ts` 的 26 个 `Info`：name / extensions / command /
/// `enabled` 条件 / `environment`）。opencode 用 Effect 做条件启用，jita 用
/// 纯本地的 `FormatterEnable`（findUp 配置文件 / 依赖 / `--help` 探测）实现。
fn spec(
    name: &str,
    ext: &[&str],
    command: &[&str],
    enable: FormatterEnable,
    environment: &[(&str, &str)],
) -> FormatterSpec {
    FormatterSpec {
        name: name.to_owned(),
        extensions: ext.iter().map(|s| s.to_string()).collect(),
        command: command.iter().map(|s| s.to_string()).collect(),
        disabled: false,
        enable,
        environment: environment
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

pub fn builtins() -> Vec<FormatterSpec> {
    use FormatterEnable::*;
    let x = Executable;
    let bun = &[("BUN_BE_BUN", "1")];
    let cf = |names: &[&str]| ConfigFiles(names.iter().map(|s| s.to_string()).collect());
    let cc = |names: &[&str], needle: &str| ConfigContains {
        files: names.iter().map(|s| s.to_string()).collect(),
        needle: needle.to_owned(),
    };
    let js = &[".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts"];
    let web = &[
        ".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts", ".html", ".htm",
        ".css", ".scss", ".sass", ".less", ".vue", ".svelte", ".json", ".jsonc", ".yaml",
        ".yml", ".toml", ".xml", ".md", ".mdx", ".graphql", ".gql",
    ];
    let rs = &[".rb", ".rake", ".gemspec", ".ru"];
    vec![
        spec("gofmt", &[".go"], &["gofmt", "-w", "$FILE"], x.clone(), &[]),
        spec("mix", &[".ex", ".exs", ".eex", ".heex", ".leex", ".neex", ".sface"], &["mix", "format", "$FILE"], x.clone(), &[]),
        spec("oxfmt", js, &["oxfmt", "$FILE"], cc(&["package.json"], "oxfmt"), bun),
        spec("prettier", web, &["prettier", "--write", "$FILE"], cc(&["package.json"], "prettier"), bun),
        spec("biome", web, &["biome", "format", "--write", "$FILE"], cf(&["biome.json", "biome.jsonc"]), bun),
        spec("zig", &[".zig", ".zon"], &["zig", "fmt", "$FILE"], x.clone(), &[]),
        spec("clang-format", &[".c", ".cc", ".cpp", ".cxx", ".c++", ".h", ".hh", ".hpp", ".hxx", ".h++", ".ino", ".C", ".H"], &["clang-format", "-i", "$FILE"], cf(&[".clang-format"]), &[]),
        spec("ktlint", &[".kt", ".kts"], &["ktlint", "-F", "$FILE"], x.clone(), &[]),
        spec("ruff", &[".py", ".pyi"], &["ruff", "format", "$FILE"], Any(vec![
            cf(&["ruff.toml", ".ruff.toml"]),
            cc(&["pyproject.toml"], "[tool.ruff]"),
            cc(&["requirements.txt", "pyproject.toml", "Pipfile"], "ruff"),
        ]), &[]),
        spec("air", &[".R"], &["air", "format", "$FILE"], HelpContains {
            args: vec!["--help".into()],
            needles: vec!["R language".into(), "formatter".into()],
        }, &[]),
        spec("uv", &[".py", ".pyi"], &["uv", "format", "--", "$FILE"], HelpSucceeds { args: vec!["format".into(), "--help".into()] }, &[]),
        spec("rubocop", rs, &["rubocop", "--autocorrect", "$FILE"], x.clone(), &[]),
        spec("standardrb", rs, &["standardrb", "--fix", "$FILE"], x.clone(), &[]),
        spec("htmlbeautifier", &[".erb", ".html.erb"], &["htmlbeautifier", "$FILE"], x.clone(), &[]),
        spec("dart", &[".dart"], &["dart", "format", "$FILE"], x.clone(), &[]),
        spec("ocamlformat", &[".ml", ".mli"], &["ocamlformat", "-i", "$FILE"], cf(&[".ocamlformat"]), &[]),
        spec("terraform", &[".tf", ".tfvars"], &["terraform", "fmt", "$FILE"], x.clone(), &[]),
        spec("latexindent", &[".tex"], &["latexindent", "-w", "-s", "$FILE"], x.clone(), &[]),
        spec("gleam", &[".gleam"], &["gleam", "format", "$FILE"], x.clone(), &[]),
        spec("shfmt", &[".sh", ".bash"], &["shfmt", "-w", "$FILE"], x.clone(), &[]),
        spec("nixfmt", &[".nix"], &["nixfmt", "$FILE"], x.clone(), &[]),
        spec("rustfmt", &[".rs"], &["rustfmt", "$FILE"], x.clone(), &[]),
        spec("pint", &[".php"], &["./vendor/bin/pint", "$FILE"], cc(&["composer.json"], "laravel/pint"), &[]),
        spec("ormolu", &[".hs"], &["ormolu", "-i", "$FILE"], x.clone(), &[]),
        spec("cljfmt", &[".clj", ".cljs", ".cljc", ".edn"], &["cljfmt", "fix", "--quiet", "$FILE"], x.clone(), &[]),
        spec("dfmt", &[".d"], &["dfmt", "-i", "$FILE"], x.clone(), &[]),
    ]
}

/// 从文件所在目录向上逐级找配置文件（对齐 opencode `FSUtil.findUp`）：
/// 到 workspace 根为止，返回所有命中的路径。
fn find_up(file: &Path, workspace: &Path, names: &[String]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dir = file.parent().unwrap_or(workspace).to_path_buf();
    loop {
        for n in names {
            let candidate = dir.join(n);
            if candidate.is_file() {
                found.push(candidate);
            }
        }
        if dir == workspace || !dir.starts_with(workspace) {
            break;
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => break,
        }
    }
    found
}

/// 命令是否存在：含 `/` 的路径（如 pint 的 `./vendor/bin/pint`）相对 workspace 判断。
fn command_exists(bin: &str, workspace: &Path) -> bool {
    if bin.contains('/') {
        workspace.join(bin).is_file()
    } else {
        which(bin)
    }
}

/// 判定某个格式化器的启用条件（文档 15 阶段 N）。`Executable` 由
/// `command_exists` 单独检查；这里处理 opencode 的条件启用语义。
fn enabled(spec: &FormatterSpec, file: &Path, workspace: &Path) -> bool {
    enabled_with(spec, file, workspace, &spec.enable)
}

fn enabled_with(spec: &FormatterSpec, file: &Path, workspace: &Path, cond: &FormatterEnable) -> bool {
    match cond {
        FormatterEnable::Executable => true,
        FormatterEnable::ConfigFiles(names) => !find_up(file, workspace, names).is_empty(),
        FormatterEnable::ConfigContains { files, needle } => find_up(file, workspace, files)
            .iter()
            .any(|p| std::fs::read_to_string(p).map(|s| s.contains(needle)).unwrap_or(false)),
        FormatterEnable::HelpContains { args, needles } => {
            match Command::new(&spec.command[0]).args(args).output() {
                Ok(o) => {
                    let first = String::from_utf8_lossy(&o.stdout);
                    let first = first.lines().next().unwrap_or("");
                    needles.iter().all(|n| first.contains(n))
                }
                Err(_) => false,
            }
        }
        FormatterEnable::HelpSucceeds { args } => Command::new(&spec.command[0])
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false),
        FormatterEnable::Any(list) => list.iter().any(|c| enabled_with(spec, file, workspace, c)),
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
            || !enabled(spec, &absolute, workspace)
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
            // 文档 15 阶段 N：把 opencode 的 `BUN_BE_BUN=1` 等 environment 传给进程。
            .envs(spec.environment.iter().map(|(k, v)| (k.as_str(), v.as_str())))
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
        // 文档 15 阶段 N：精确对齐 opencode builtins.ts 的 26 个格式化器。
        assert_eq!(specs.len(), 26, "内置表应精确对齐 opencode 26 个：{:?}", specs.iter().map(|s| &s.name).collect::<Vec<_>>());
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
    fn builtins_match_opencode_conditions_and_environment() {
        let specs = builtins();
        let get = |n: &str| specs.iter().find(|s| s.name == n).unwrap();
        // 条件启用类型对齐 opencode
        assert_eq!(get("rustfmt").enable, FormatterEnable::Executable);
        assert!(matches!(get("clang-format").enable, FormatterEnable::ConfigFiles(_)));
        assert!(matches!(get("prettier").enable, FormatterEnable::ConfigContains { .. }));
        assert!(matches!(get("ruff").enable, FormatterEnable::Any(_)));
        assert!(matches!(get("air").enable, FormatterEnable::HelpContains { .. }));
        assert!(matches!(get("uv").enable, FormatterEnable::HelpSucceeds { .. }));
        // BUN_BE_BUN=1
        assert_eq!(get("prettier").environment.get("BUN_BE_BUN").map(String::as_str), Some("1"));
        // pint 用项目内 vendor 二进制
        assert_eq!(get("pint").command[0], "./vendor/bin/pint");
        // 所有 spec 的命令都含 $FILE
        assert!(specs.iter().all(|s| s.command.iter().any(|a| a == "$FILE")));
    }

    #[test]
    fn config_contains_condition_enables_only_with_matching_project_file() {
        let dir = std::env::temp_dir().join(format!("jita-fmt-cond-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let file = dir.join("src").join("a.ts");
        std::fs::write(&file, "x").unwrap();
        let prettier = builtins().into_iter().find(|s| s.name == "prettier").unwrap();
        // 无 package.json → 不启用
        assert!(!enabled(&prettier, &file, &dir));
        // package.json 不含 prettier → 不启用
        std::fs::write(dir.join("package.json"), r#"{"dependencies":{"eslint":"1"}}"#).unwrap();
        assert!(!enabled(&prettier, &file, &dir));
        // package.json 含 prettier 依赖 → 启用（且从子目录 findUp 命中）
        std::fs::write(dir.join("package.json"), r#"{"devDependencies":{"prettier":"3"}}"#).unwrap();
        assert!(enabled(&prettier, &file, &dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_files_and_any_conditions() {
        let dir = std::env::temp_dir().join(format!("jita-fmt-any-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cpp = dir.join("a.cpp");
        std::fs::write(&cpp, "x").unwrap();
        let clang = builtins().into_iter().find(|s| s.name == "clang-format").unwrap();
        assert!(!enabled(&clang, &cpp, &dir));
        std::fs::write(dir.join(".clang-format"), "BasedOnStyle: LLVM\n").unwrap();
        assert!(enabled(&clang, &cpp, &dir));
        // ruff 的 Any：ruff.toml 命中
        let py = dir.join("a.py");
        std::fs::write(&py, "x").unwrap();
        let ruff = builtins().into_iter().find(|s| s.name == "ruff").unwrap();
        assert!(!enabled(&ruff, &py, &dir));
        std::fs::write(dir.join("ruff.toml"), "line-length = 88\n").unwrap();
        assert!(enabled(&ruff, &py, &dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn environment_is_passed_to_formatter_process() {
        let dir = std::env::temp_dir().join(format!("jita-fmt-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("marker.sh");
        std::fs::write(&script, "#!/bin/sh\nprintf '%s' \"$JITA_FMT_MARKER\" >> \"$1\"\n").unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "base:").unwrap();
        let mut s = FormatterSpec {
            name: "marker".into(),
            extensions: vec![".txt".into()],
            command: vec!["sh".into(), script.display().to_string(), "$FILE".into()],
            ..Default::default()
        };
        s.environment.insert("JITA_FMT_MARKER".into(), "ENV_OK".into());
        let outcomes = format_file(&file, &[s], &dir);
        assert_eq!(outcomes.len(), 1, "sh 存在应执行：{outcomes:?}");
        assert!(std::fs::read_to_string(&file).unwrap().contains("ENV_OK"), "environment 应传给格式化器进程");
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
