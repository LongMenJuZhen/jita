//! instructions 发现（对齐 opencode `core/instruction-discovery.ts` / `session/instructions.ts`）。
//!
//! 逐级发现 `AGENTS.md` / `CLAUDE.md`（项目根向父目录）、
//! `~/.config/jita/AGENTS.md`、`<project>/.jita/instruction/**/*.md`。

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionFile {
    pub path: PathBuf,
    pub content: String,
}

pub const ROOT_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// 项目内从当前目录向上逐级找 AGENTS.md / CLAUDE.md。
pub fn discover_root(project: &Path) -> Vec<InstructionFile> {
    let mut out = Vec::new();
    let mut current = Some(project);
    while let Some(dir) = current {
        for name in ROOT_FILES {
            let path = dir.join(name);
            if let Ok(content) = std::fs::read_to_string(&path) {
                out.push(InstructionFile { path, content });
            }
        }
        current = dir.parent();
    }
    out
}

pub fn discover(project: &Path) -> Vec<InstructionFile> {
    let mut out = discover_root(project);
    if let Some(home) = std::env::var_os("HOME") {
        let global = PathBuf::from(home).join(".config").join("jita").join("AGENTS.md");
        if let Ok(content) = std::fs::read_to_string(&global) {
            out.push(InstructionFile { path: global, content });
        }
    }
    let custom = project.join(".jita").join("instruction");
    if custom.exists() {
        for entry in walkdir::WalkDir::new(&custom)
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.path().extension().and_then(|e| e.to_str()) == Some("md") {
                if let Ok(content) = std::fs::read_to_string(entry.path()) {
                    out.push(InstructionFile {
                        path: entry.path().to_path_buf(),
                        content,
                    });
                }
            }
        }
    }
    out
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
        let files = discover(&root);
        assert!(files.iter().any(|f| f.content.contains("ALWAYS use Rust")));
        assert!(files.iter().any(|f| f.content.contains("Prefer small functions")));
        let text = render(&files);
        assert!(text.contains("# Instructions"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
