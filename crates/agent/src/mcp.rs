//! MCP 桥（对齐 opencode `core/tool/mcp.ts` / `core/mcp/*`）。
//! 配置从 `~/.config/jita/mcp.json` 或项目 `.jita/mcp.json` 读取；
//! 工具/资源声明由 `mcp-resource` / `mcp-events` 工具消费。

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    /// stdio / http / remote
    pub transport: String,
    pub command: Option<String>,
    pub url: Option<String>,
    /// 声明的工具名（供 Registry 注册 MCP 工具时使用）
    #[serde(default)]
    pub tools: Vec<String>,
    /// uri → 内容（本地模拟/缓存的资源）
    #[serde(default)]
    pub resources: BTreeMap<String, String>,
    #[serde(default)]
    pub enabled: bool,
}

pub fn config_paths(workspace: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        out.push(std::path::PathBuf::from(home).join(".config").join("jita").join("mcp.json"));
    }
    out.push(workspace.join(".jita").join("mcp.json"));
    out
}

pub fn load_config(workspace: &Path) -> Vec<McpServer> {
    for path in config_paths(workspace) {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(servers) = serde_json::from_str::<Vec<McpServer>>(&text) {
                return servers.into_iter().filter(|s| s.enabled).collect();
            }
        }
    }
    Vec::new()
}

/// 把 MCP server 声明的工具名映射成带命名空间的工具名（对齐 opencode）。
pub fn namespaced(server: &McpServer, tool: &str) -> String {
    format!("{}_{}", server.name, tool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_config_returns_only_enabled_servers() {
        let dir = std::env::temp_dir().join(format!("jita-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".jita")).unwrap();
        std::fs::write(
            dir.join(".jita/mcp.json"),
            r#"[{"name":"fs","transport":"stdio","command":"npx -y fs-mcp","tools":["list"],"resources":{"file:///a":"hello"},"enabled":true},
                {"name":"off","transport":"http","url":"https://x","enabled":false}]"#,
        )
        .unwrap();
        let servers = load_config(&dir);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "fs");
        assert_eq!(namespaced(&servers[0], "list"), "fs_list");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
