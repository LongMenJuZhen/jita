//! MCP 桥（对齐 opencode `core/tool/mcp.ts` / `core/mcp/*`）。
//! 配置从 `~/.config/jita/mcp.json` 或项目 `.jita/mcp.json` 读取；
//! 工具/资源声明由 `mcp-resource` / `mcp-events` 工具消费。

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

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

/// stdio MCP 客户端（newline-delimited JSON-RPC）。
/// 真实启动 server 进程、initialize、tools/list、tools/call，不依赖 node/wrangler。
pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    pub fn spawn(server: &McpServer) -> Result<Self> {
        anyhow::ensure!(
            server.transport == "stdio",
            "目前只支持 stdio MCP server：{}",
            server.transport
        );
        let command = server
            .command
            .as_deref()
            .context("stdio MCP server 缺少 command")?;
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("启动 MCP server {} 失败", server.name))?;
        let stdin = child.stdin.take().context("MCP stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("MCP stdout")?);
        Ok(Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        })
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        writeln!(self.stdin, "{}", msg)?;
        self.stdin.flush()?;
        // 跳过 notification（没有 id），直到拿到本请求的响应
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line)?;
            if n == 0 {
                bail!("MCP server 提前退出（{method}）");
            }
            let v: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = v.get("error") {
                    bail!("MCP 错误：{err}");
                }
                return Ok(v.get("result").cloned().unwrap_or(json!({})));
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        writeln!(self.stdin, "{}", msg)?;
        self.stdin.flush()?;
        Ok(())
    }

    pub fn initialize(&mut self) -> Result<Value> {
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "jita", "version": "0.1.0"},
            }),
        )?;
        self.notify("notifications/initialized", json!({}))?;
        Ok(result)
    }

    pub fn list_tools(&mut self) -> Result<Vec<String>> {
        let result = self.request("tools/list", json!({}))?;
        Ok(result["tools"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect())
    }

    pub fn call_tool(&mut self, name: &str, args: &Value) -> Result<Value> {
        self.request("tools/call", json!({ "name": name, "arguments": args }))
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdio_client_initializes_lists_and_calls_tools() {
        let dir = std::env::temp_dir().join(format!("jita-mcp-stdio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = r#"import sys, json
for line in sys.stdin:
    try:
        req = json.loads(line)
    except Exception:
        continue
    m = req.get("method")
    rid = req.get("id")
    if m == "initialize":
        out = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05"}}
    elif m == "tools/list":
        out = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo", "description": "echo"}]}}
    elif m == "tools/call":
        out = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "pong"}]}}
    else:
        continue
    print(json.dumps(out))
    sys.stdout.flush()
"#;
        let file = dir.join("mock_mcp.py");
        std::fs::write(&file, script).unwrap();
        let server = McpServer {
            name: "mock".into(),
            transport: "stdio".into(),
            command: Some(format!("python3 {}", file.display())),
            url: None,
            tools: vec![],
            resources: BTreeMap::new(),
            enabled: true,
        };
        let mut client = McpClient::spawn(&server).unwrap();
        let info = client.initialize().unwrap();
        assert_eq!(info["protocolVersion"], "2024-11-05");
        let tools = client.list_tools().unwrap();
        assert_eq!(tools, vec!["echo".to_owned()]);
        let result = client.call_tool("echo", &serde_json::json!({"text": "ping"})).unwrap();
        assert!(result.to_string().contains("pong"));
        let _ = std::fs::remove_dir_all(&dir);
    }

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
