//! instructions 发现（对齐 opencode `core/instruction-discovery.ts`）。
//!
//! - 全局：`~/.config/jita/AGENTS.md`；缺失时（claude 开启）回退 `~/.claude/CLAUDE.md`
//! - 项目：从当前目录向上逐级（nearest→farthest）找 `AGENTS.md`，
//!   同目录不存在时以 `CLAUDE.md` 作为回退（opencode `preferAgents`）
//! - 额外：`<project>/.jita/instruction/**/*.md` 与 config.instructions（上层注入）
//! - 渲染顺序：global 先，然后 nearest→farthest project（对齐 opencode 注释）

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionFile {
    pub path: PathBuf,
    pub content: String,
}

/// 候选文件名（对齐 opencode `filenames()`：CLAUDE.md 是 AGENTS.md 的回退）。
pub const ROOT_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// `claude` 开关（对齐 opencode `Options.claude`，默认开启；
/// `JITA_INSTRUCTION_CLAUDE=0|false` 可关闭 CLAUDE.md 回退）。
pub fn claude_enabled() -> bool {
    std::env::var("JITA_INSTRUCTION_CLAUDE")
        .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
        .unwrap_or(true)
}

/// 单个目录的候选：AGENTS.md 优先；缺失且 claude 开启时回退 CLAUDE.md。
/// 对齐 opencode `preferAgents`：同目录有 AGENTS.md 就不读 CLAUDE.md。
pub fn prefer_agents(dir: &Path, claude: bool) -> Option<PathBuf> {
    let agents = dir.join(ROOT_FILES[0]);
    if agents.is_file() {
        return Some(agents);
    }
    if claude {
        let claude_md = dir.join(ROOT_FILES[1]);
        if claude_md.is_file() {
            return Some(claude_md);
        }
    }
    None
}

fn push_if_readable(out: &mut Vec<InstructionFile>, path: PathBuf) {
    if let Ok(content) = std::fs::read_to_string(&path) {
        out.push(InstructionFile { path, content });
    }
}

/// 项目内从当前目录向上逐级找 AGENTS.md / CLAUDE.md（回退语义）。
pub fn discover_root(project: &Path) -> Vec<InstructionFile> {
    discover_root_with(project, claude_enabled())
}

pub fn discover_root_with(project: &Path, claude: bool) -> Vec<InstructionFile> {
    let mut out = Vec::new();
    let mut current = Some(project);
    while let Some(dir) = current {
        if let Some(path) = prefer_agents(dir, claude) {
            push_if_readable(&mut out, path);
        }
        current = dir.parent();
    }
    out
}

/// 全局 instructions：配置文件优先，claude 开启时回退 `~/.claude/CLAUDE.md`
/// （对齐 opencode「~/.claude/CLAUDE.md when the global AGENTS.md is missing」）。
fn discover_global(home: &Path, claude: bool) -> Vec<InstructionFile> {
    let mut out = Vec::new();
    let config_agents = home.join(".config").join("jita").join("AGENTS.md");
    if config_agents.is_file() {
        push_if_readable(&mut out, config_agents);
    } else if claude {
        let claude_global = home.join(".claude").join("CLAUDE.md");
        if claude_global.is_file() {
            push_if_readable(&mut out, claude_global);
        }
    }
    out
}

/// 可注入 HOME 的纯发现逻辑（测试隔离，不依赖全局环境变量）。
pub fn discover_with_home(
    project: &Path,
    home: Option<&Path>,
    claude: bool,
) -> Vec<InstructionFile> {
    // 对齐 opencode：global 先，然后 nearest→farthest project
    let mut out = Vec::new();
    if let Some(h) = home {
        out.extend(discover_global(h, claude));
    }
    out.extend(discover_root_with(project, claude));
    let custom = project.join(".jita").join("instruction");
    if custom.exists() {
        for entry in walkdir::WalkDir::new(&custom)
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.path().extension().and_then(|e| e.to_str()) == Some("md") {
                push_if_readable(&mut out, entry.path().to_path_buf());
            }
        }
    }
    out
}

pub fn discover(project: &Path) -> Vec<InstructionFile> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    discover_with_home(project, home.as_deref(), claude_enabled())
}

/// 组装成模型可见的 instructions 段落（带来源，便于追溯）。
pub fn render(files: &[InstructionFile]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut out = String::from("# Instructions\n\n");
    for f in files {
        out.push_str(&format!(
            "## {}\n\n{}\n\n",
            f.path.display(),
            f.content.trim()
        ));
    }
    out
}

pub fn instructions_text(project: &Path) -> String {
    render(&discover(project))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_root_and_custom_instructions() {
        let root = std::env::temp_dir().join(format!("jita-instr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".jita/instruction")).unwrap();
        std::fs::write(root.join("AGENTS.md"), "ALWAYS use Rust").unwrap();
        std::fs::write(root.join(".jita/instruction/extra.md"), "Prefer small functions").unwrap();
        // home=None 隔离真实 HOME 的全局 CLAUDE.md
        let files = discover_with_home(&root, None, true);
        assert!(files.iter().any(|f| f.content.contains("ALWAYS use Rust")));
        assert!(files.iter().any(|f| f.content.contains("Prefer small functions")));
        let text = render(&files);
        assert!(text.contains("# Instructions"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn claude_md_is_a_fallback_not_a_duplicate() {
        let root = std::env::temp_dir().join(format!("jita-instr-fb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // 同目录同时有 AGENTS.md 与 CLAUDE.md → 只收 AGENTS.md
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/AGENTS.md"), "AGENT RULE").unwrap();
        std::fs::write(root.join("a/CLAUDE.md"), "CLAUDE RULE").unwrap();
        // 另一目录只有 CLAUDE.md → 回退收它
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(root.join("b/CLAUDE.md"), "CLAUDE FALLBACK").unwrap();

        let with_agents = discover_root_with(&root.join("a"), true);
        assert_eq!(with_agents.len(), 1, "同目录不应重复收两个文件");
        assert!(with_agents[0].content.contains("AGENT RULE"));
        assert!(!with_agents.iter().any(|f| f.content.contains("CLAUDE RULE")));

        let claude_only = discover_root_with(&root.join("b"), true);
        assert!(claude_only.iter().any(|f| f.content.contains("CLAUDE FALLBACK")));

        // claude 关闭时，只有 CLAUDE.md 的目录不产 instruction
        assert!(discover_root_with(&root.join("b"), false).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn global_claude_md_fallback_and_global_first_order() {
        let root = std::env::temp_dir().join(format!("jita-instr-global-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let project = root.join("project");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        // 全局 config AGENTS.md 缺失，只有 ~/.claude/CLAUDE.md
        std::fs::write(home.join(".claude/CLAUDE.md"), "GLOBAL CLAUDE RULE").unwrap();
        std::fs::write(project.join("AGENTS.md"), "PROJECT RULE").unwrap();

        let files = discover_with_home(&project, Some(&home), true);
        assert!(files.iter().any(|f| f.content.contains("GLOBAL CLAUDE RULE")));
        assert!(files.iter().any(|f| f.content.contains("PROJECT RULE")));
        // global 排在 project 前面（对齐 opencode 渲染顺序）
        assert!(files[0].content.contains("GLOBAL CLAUDE RULE"), "global 应先加载：{files:?}");

        // 全局 AGENTS.md 存在时优先，不再读 ~/.claude/CLAUDE.md
        std::fs::create_dir_all(home.join(".config/jita")).unwrap();
        std::fs::write(home.join(".config/jita/AGENTS.md"), "GLOBAL AGENT RULE").unwrap();
        let files2 = discover_with_home(&project, Some(&home), true);
        assert!(files2.iter().any(|f| f.content.contains("GLOBAL AGENT RULE")));
        assert!(!files2.iter().any(|f| f.content.contains("GLOBAL CLAUDE RULE")));
        let _ = std::fs::remove_dir_all(&root);
    }
}
