//! `jita-agent`：agent 定义、权限、工具、提示词与会话增强（文档 15）。
//!
//! 对照 opencode v2.3.0 的 agent 功能实现；不依赖 goose，
//! 由 `jita-session` 接入 GDK 的工具 provider 与 system prompt。

pub mod command;
pub mod config;
pub mod definition;
pub mod formatter;
pub mod hooks;
pub mod instruction;
pub mod lsp;
pub mod mcp;
pub mod permission;
pub mod prompt;
pub mod reference;
pub mod session;
pub mod skill;
pub mod todo;
pub mod tools;

pub use definition::{
    AgentInfo, AgentMode, AgentRegistry, builtin_prompt, builtins, default_roots, discover,
    load_default_agent, load_markdown, split_frontmatter,
};
pub use permission::{
    Decision, PermissionEffect, PermissionGate, PermissionRequest, PermissionRule, Reply, Ruleset,
    default_rules, evaluate, evaluate_many, expand_home, is_path_action, wildcard_match,
};
