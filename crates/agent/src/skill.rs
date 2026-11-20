//! skills（对齐 opencode `core/skill.ts` / `core/config/plugin/skill.ts`）。
//! `<root>/skill/<name>/SKILL.md` 或 `<root>/skill/<name>.md`，
//! frontmatter：`name` / `description`，正文是 skill 内容。

use anyhow::Result;
use std::path::PathBuf;

use crate::definition::split_frontmatter;
use crate::tools::SkillInfo;

pub fn load_skill(id: &str, content: &str, path: PathBuf) -> Result<SkillInfo> {
    let (fm, body) = split_frontmatter(content);
    let get = |key: &str| -> Option<String> {
        fm.get(key).and_then(|v| v.as_str()).map(str::to_owned)
    };
    Ok(SkillInfo {
        id: id.to_owned(),
        name: get("name").unwrap_or_else(|| id.to_owned()),
        description: get("description").unwrap_or_default(),
        content: body,
        path,
    })
}

/// 把单个目录当作 skill 根目录发现（`<dir>/<name>/SKILL.md` 或 `<dir>/<name>.md`）。
pub fn discover_from(dir: &PathBuf) -> Result<Vec<SkillInfo>> {
    let mut out = Vec::new();
    if !dir.exists() {
        return Ok(out);
    }
    for entry in walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let is_skill_md = path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md");
        let id = if is_skill_md {
            path.parent()
                .and_then(|p| p.strip_prefix(dir).ok())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default()
        } else {
            path.strip_prefix(dir)
                .unwrap_or(path)
                .with_extension("")
                .to_string_lossy()
                .replace('\\', "/")
        };
        if id.is_empty() {
            continue;
        }
        let content = std::fs::read_to_string(path)?;
        out.push(load_skill(&id, &content, path.to_path_buf())?);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

pub fn discover(roots: &[PathBuf]) -> Result<Vec<SkillInfo>> {
    let mut out = Vec::new();
    for root in roots {
        out.extend(discover_from(&root.join("skill"))?);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// skill:// URI（对齐 opencode `Skill.uri`）。
pub fn uri(id: &str, file: Option<&str>) -> String {
    match file {
        Some(f) => format!("skill://{id}/{f}"),
        None => format!("skill://{id}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_skill_frontmatter_and_body() {
        let skill = load_skill(
            "review",
            "---\nname: Code Review\ndescription: Review a diff\n---\nCheck the diff carefully",
            PathBuf::from("/tmp/SKILL.md"),
        )
        .unwrap();
        assert_eq!(skill.name, "Code Review");
        assert_eq!(skill.description, "Review a diff");
        assert!(skill.content.contains("Check the diff"));
        assert_eq!(uri("review", Some("scripts/run.sh")), "skill://review/scripts/run.sh");
    }

    #[test]
    fn discover_skill_md_and_flat_files() {
        let root = std::env::temp_dir().join(format!("jita-skill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("skill/deep")).unwrap();
        std::fs::write(
            root.join("skill/deep/SKILL.md"),
            "---\ndescription: Deep skill\n---\nDeep body",
        )
        .unwrap();
        std::fs::write(root.join("skill/flat.md"), "---\ndescription: Flat\n---\nFlat body").unwrap();
        let skills = discover(&[root.clone()]).unwrap();
        assert_eq!(skills.len(), 2);
        assert_eq!(skills[0].id, "deep");
        assert_eq!(skills[1].id, "flat");
        let _ = std::fs::remove_dir_all(&root);
    }
}
