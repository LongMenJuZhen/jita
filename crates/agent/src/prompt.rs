//! system prompt 组装（对齐 opencode `core/session/system-prompt.ts`）。
//! 身份 + 环境 + instructions + agent 系统提示 + 工具清单 + 副作用约束。

use std::path::Path;

use crate::definition::AgentInfo;
use crate::instruction::{self, InstructionFile};
use crate::tools::ToolDescriptor;

pub fn environment(project: &Path) -> String {
    format!(
        "Platform: {}\nWorking directory: {}\nDate: {}\nShell: sh",
        std::env::consts::OS,
        project.display(),
        // 不引入 chrono：用系统时间的天数做一个稳定的日期标签
        days_since_epoch()
    )
}

fn days_since_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86_400
}

pub fn system_prompt(
    agent: &AgentInfo,
    project: &Path,
    tools: &[ToolDescriptor],
) -> String {
    system_prompt_with_extra(agent, project, tools, &[])
}

/// 文档 15 阶段 H：在内置 instructions 之外追加 config 声明的额外
/// instructions（本地路径 / glob / URL），对齐 opencode `config.instructions`。
pub fn system_prompt_with_extra(
    agent: &AgentInfo,
    project: &Path,
    tools: &[ToolDescriptor],
    extra: &[InstructionFile],
) -> String {
    let mut parts = vec![
        format!(
            "You are Jita, a coding agent. Active agent: {} ({}).\n{}",
            agent.name,
            agent.id,
            if agent.description.is_empty() {
                String::new()
            } else {
                agent.description.clone()
            }
        ),
        format!("# Environment\n\n{}", environment(project)),
    ];
    let mut files = instruction::discover(project);
    files.extend(extra.iter().cloned());
    let instructions = instruction::render(&files);
    if !instructions.is_empty() {
        parts.push(instructions);
    }
    if let Some(system) = &agent.system {
        parts.push(format!("# Agent instructions\n\n{}", system));
    }
    let tool_list = tools
        .iter()
        .map(|t| format!("- {}: {}", t.name, t.description))
        .collect::<Vec<_>>()
        .join("\n");
    parts.push(format!(
        "# Tools\n\n{}\n\nCall tools with their declared parameters. Prefer read/grep/glob before writing.",
        tool_list
    ));
    parts.push(
        "# Side effects\n\nExternal side effects (git push, messages, network writes) require an intent record before execution and must never be repeated after a failover. Internal file writes are idempotent."
            .into(),
    );
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Registry;

    #[test]
    fn prompt_contains_identity_environment_instructions_and_tools() {
        let root = std::env::temp_dir().join(format!("jita-prompt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("CLAUDE.md"), "Use cargo test").unwrap();
        let agent = crate::definition::builtins()
            .into_iter()
            .find(|a| a.id == "build")
            .unwrap();
        let prompt = system_prompt(&agent, &root, &Registry::all().descriptors());
        assert!(prompt.contains("Active agent: Build"));
        assert!(prompt.contains("# Environment"));
        assert!(prompt.contains("Use cargo test"));
        assert!(prompt.contains("- write:"));
        assert!(prompt.contains("# Side effects"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plan_prompt_is_read_only() {
        let root = std::env::temp_dir().join(format!("jita-plan-prompt-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let plan = crate::definition::builtins()
            .into_iter()
            .find(|a| a.id == "plan")
            .unwrap();
        let prompt = system_prompt(&plan, &root, &Registry::all().allowed_descriptors(&plan));
        assert!(prompt.contains("read-only planning mode"));
        assert!(!prompt.contains("- write:"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn system_prompt_with_extra_includes_config_instructions() {
        let root = std::env::temp_dir().join(format!("jita-prompt-extra-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("CLAUDE.md"), "BASE RULE").unwrap();
        let agent = crate::definition::builtins()
            .into_iter()
            .find(|a| a.id == "build")
            .unwrap();
        let extra = vec![InstructionFile {
            path: root.join("team.md"),
            content: "CONFIG RULE SENTINEL".into(),
        }];
        let prompt = system_prompt_with_extra(&agent, &root, &Registry::all().descriptors(), &extra);
        assert!(prompt.contains("BASE RULE"));
        assert!(prompt.contains("CONFIG RULE SENTINEL"), "config instructions 应注入：{prompt}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
