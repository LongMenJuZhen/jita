//! LSP 诊断（文档 15 阶段 H，对齐 opencode `schema/config/lsp.ts` 的
//! `Server{command, extensions, env, initialization, disabled}`）。
//!
//! 真实的 stdio LSP 客户端：LSP 标准的 `Content-Length` 帧协议，
//! `initialize` → `initialized` → `textDocument/didOpen` →
//! 收集 `textDocument/publishDiagnostics` → `shutdown`/`exit`。
//! 外部语言服务器二进制（rust-analyzer / gopls / tsserver …）由用户提供，
//! 未配置或拉不起来时明确报错，不静默成功。

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// 一个 LSP server 的配置（对齐 opencode `Config.LSP.Server`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspServer {
    pub name: String,
    pub command: Vec<String>,
    pub extensions: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub initialization: Value,
    pub disabled: bool,
}

/// 从 config.lsp 的 JSON 值解析 server 列表。
/// `false` / `{disabled:true}` 关闭；map 的 key 是 server 名。
pub fn parse_servers(value: &Value) -> Vec<LspServer> {
    let Value::Object(map) = value else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, entry) in map {
        let Value::Object(e) = entry else { continue };
        let disabled = e.get("disabled").and_then(Value::as_bool).unwrap_or(false);
        let command: Vec<String> = e
            .get("command")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if command.is_empty() || disabled {
            continue;
        }
        let extensions: Vec<String> = e
            .get("extensions")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let env: BTreeMap<String, String> = e
            .get("env")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let initialization = e
            .get("initialization")
            .cloned()
            .unwrap_or_else(|| json!({}));
        out.push(LspServer {
            name: name.clone(),
            command,
            extensions,
            env,
            initialization,
            disabled,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 按文件扩展名选择匹配的 server（扩展名形如 `.rs`）。
pub fn server_for<'a>(servers: &'a [LspServer], path: &Path) -> Option<&'a LspServer> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))?;
    servers
        .iter()
        .find(|s| !s.disabled && (s.extensions.is_empty() || s.extensions.iter().any(|e| e == &ext)))
}

fn language_id(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "rs" => "rust",
        "go" => "go",
        "py" | "pyi" => "python",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "jsx" => "javascriptreact",
        "json" => "json",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" => "cpp",
        "sh" | "bash" => "shellscript",
        "md" => "markdown",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        _ => "plaintext",
    }
}

/// 读一个 LSP 帧（headers + Content-Length + JSON body）。
fn read_frame<R: BufRead>(reader: &mut R) -> Result<Option<Value>> {
    let mut length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            length = rest.trim().parse::<usize>().ok();
        }
    }
    let n = length.context("LSP 帧缺少 Content-Length")?;
    let mut body = vec![0u8; n];
    reader.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

/// stdio LSP 客户端。读线程持续把帧送进 channel，主线程用 `recv_timeout`
/// 收集诊断，避免没有 diagnostics 时永久阻塞。
pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    next_id: i64,
    rx: Receiver<Value>,
}

impl LspClient {
    pub fn spawn(server: &LspServer, workspace: &Path) -> Result<Self> {
        anyhow::ensure!(!server.command.is_empty(), "LSP server {} 缺少 command", server.name);
        let mut cmd = Command::new(&server.command[0]);
        cmd.args(&server.command[1..])
            .current_dir(workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in &server.env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("启动 LSP server {} 失败", server.name))?;
        let stdin = child.stdin.take().context("LSP stdin")?;
        let stdout: ChildStdout = child.stdout.take().context("LSP stdout")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_frame(&mut reader) {
                    Ok(Some(v)) => {
                        if tx.send(v).is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            next_id: 1,
            rx,
        })
    }

    fn write_frame(&mut self, msg: &Value) -> Result<()> {
        let body = serde_json::to_string(msg)?;
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
        self.stdin.flush()?;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<i64> {
        let id = self.next_id;
        self.next_id += 1;
        self.write_frame(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        }))?;
        Ok(id)
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.write_frame(&json!({
            "jsonrpc": "2.0", "method": method, "params": params,
        }))
    }

    /// 对单个文件跑一轮诊断，返回 diagnostics 数组。
    pub fn diagnostics(&mut self, path: &Path, workspace: &Path, server: &LspServer) -> Result<Vec<Value>> {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            workspace.join(path)
        };
        let uri = format!("file://{}", absolute.display());
        let text = std::fs::read_to_string(&absolute).unwrap_or_default();
        let root_uri = format!("file://{}", workspace.display());
        let init_id = self.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {},
                "initializationOptions": server.initialization,
            }),
        )?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut diags: Vec<Value> = Vec::new();
        let mut opened = false;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match self.rx.recv_timeout(remaining) {
                Ok(v) => {
                    if v.get("id").and_then(Value::as_i64) == Some(init_id) {
                        self.notify("initialized", json!({}))?;
                        self.notify(
                            "textDocument/didOpen",
                            json!({ "textDocument": {
                                "uri": uri,
                                "languageId": language_id(&absolute),
                                "version": 1,
                                "text": text,
                            }}),
                        )?;
                        opened = true;
                    } else if v["method"] == "textDocument/publishDiagnostics" {
                        if let Some(d) = v["params"]["diagnostics"].as_array() {
                            diags.extend(d.iter().cloned());
                        }
                        if opened && !diags.is_empty() {
                            break;
                        }
                    }
                }
                Err(_) => break, // 超时或 server 退出
            }
        }
        // 礼貌收尾（不等响应）；Drop 里 kill 兜底
        let _ = self.request("shutdown", Value::Null);
        let _ = self.notify("exit", json!({}));
        Ok(diags)
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 便捷入口：从 servers 里选一个，跑诊断。未配置明确报错。
pub fn diagnose(
    servers: &[LspServer],
    path: &Path,
    workspace: &Path,
) -> Result<(String, Vec<Value>)> {
    anyhow::ensure!(
        !servers.is_empty(),
        "未配置 LSP server（config.lsp 或 lsp-diagnostics 需要外部语言服务器二进制）"
    );
    let server = server_for(servers, path)
        .with_context(|| format!("没有匹配 {} 的 LSP server", path.display()))?;
    let mut client = LspClient::spawn(server, workspace)?;
    let diags = client.diagnostics(path, workspace, server)?;
    Ok((server.name.clone(), diags))
}

/// agent 可调用的 `lsp-diagnostics` 工具：对指定文件跑一轮 LSP 诊断。
/// 对齐 opencode 的 LSP 能力；未配置 server 时明确报错（不静默成功）。
pub struct LspDiagnosticsTool;

impl crate::tools::Tool for LspDiagnosticsTool {
    fn name(&self) -> &'static str {
        "lsp-diagnostics"
    }
    fn description(&self) -> &'static str {
        "对文件跑 LSP 诊断（需 config.lsp 配置外部语言服务器）"
    }
    fn parameters(&self) -> Value {
        crate::tools::object(
            json!({
                "filePath": {"type": "string"},
                "path": {"type": "string"},
            }),
            &["filePath"],
        )
    }
    fn execute(
        &self,
        args: &Value,
        ctx: &crate::tools::ToolContext,
    ) -> Result<crate::tools::ToolResult> {
        let raw = args
            .get("filePath")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("lsp-diagnostics: 缺少 filePath"))?;
        let path = ctx.safe_path(raw)?;
        anyhow::ensure!(path.is_file(), "lsp-diagnostics: 文件不存在 {}", path.display());
        let (server, diags) = diagnose(&ctx.lsp_servers, &path, &ctx.workspace)?;
        let summary = summarize(&diags);
        Ok(crate::tools::ToolResult::json(
            format!("lsp-diagnostics {}", path.display()),
            json!({
                "server": server,
                "path": raw,
                "count": diags.len(),
                "diagnostics": diags,
                "summary": summary,
            }),
            if diags.is_empty() {
                format!("{server}：无诊断")
            } else {
                format!("{server}：{} 条诊断\n{}", diags.len(), summary.join("\n"))
            },
        ))
    }
}

/// 供工具/测试使用：把 diagnostics 归一化成紧凑摘要。
pub fn summarize(diags: &[Value]) -> Vec<String> {
    diags
        .iter()
        .map(|d| {
            let sev = match d["severity"].as_i64() {
                Some(1) => "error",
                Some(2) => "warning",
                Some(3) => "info",
                _ => "hint",
            };
            let line = d["range"]["start"]["line"].as_i64().unwrap_or(0) + 1;
            let msg = d["message"].as_str().unwrap_or("");
            format!("{sev}:{line}: {msg}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_servers_from_config_value() {
        let v = json!({
            "rust": {
                "command": ["rust-analyzer"],
                "extensions": [".rs"],
                "env": {"RUST_BACKTRACE": "1"},
                "initialization": {"checkOnSave": true}
            },
            "disabled-one": {"disabled": true, "command": ["x"]},
            "no-command": {"extensions": [".txt"]},
        });
        let servers = parse_servers(&v);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "rust");
        assert_eq!(servers[0].command, vec!["rust-analyzer".to_owned()]);
        assert_eq!(servers[0].env.get("RUST_BACKTRACE").map(String::as_str), Some("1"));
        assert_eq!(parse_servers(&json!(false)), vec![]);
    }

    #[test]
    fn server_for_matches_extension() {
        let servers = vec![LspServer {
            name: "rust".into(),
            command: vec!["rust-analyzer".into()],
            extensions: vec![".rs".into()],
            env: BTreeMap::new(),
            initialization: json!({}),
            disabled: false,
        }];
        assert!(server_for(&servers, Path::new("src/main.rs")).is_some());
        assert!(server_for(&servers, Path::new("a.py")).is_none());
    }

    #[test]
    fn stdio_lsp_client_runs_full_diagnostics_flow() {
        let dir = std::env::temp_dir().join(format!("jita-lsp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // mock LSP server：Content-Length 帧，didOpen 后发一条 diagnostic
        let script = r#"import sys, json
def read():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        if b":" in line:
            k, v = line.decode().split(":", 1)
            headers[k.strip().lower()] = v.strip()
    n = int(headers.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(n)) if n else {}
def send(obj):
    body = json.dumps(obj).encode()
    sys.stdout.buffer.write(b"Content-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
    sys.stdout.buffer.flush()
while True:
    req = read()
    if req is None:
        break
    m = req.get("method")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": req["id"], "result": {"capabilities": {}}})
    elif m == "textDocument/didOpen":
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {
            "uri": req["params"]["textDocument"]["uri"],
            "diagnostics": [{"severity": 1, "range": {"start": {"line": 0, "character": 0}}, "message": "MOCK DIAGNOSTIC"}]
        }})
    elif m == "shutdown":
        send({"jsonrpc": "2.0", "id": req.get("id"), "result": None})
    elif m == "exit":
        break
"#;
        let py = dir.join("mock_lsp.py");
        std::fs::write(&py, script).unwrap();
        let file = dir.join("a.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let servers = vec![LspServer {
            name: "mock".into(),
            command: vec!["python3".into(), py.display().to_string()],
            extensions: vec![".rs".into()],
            env: BTreeMap::new(),
            initialization: json!({}),
            disabled: false,
        }];
        let (name, diags) = diagnose(&servers, &file, &dir).unwrap();
        assert_eq!(name, "mock");
        assert_eq!(diags.len(), 1);
        assert_eq!(summarize(&diags), vec!["error:1: MOCK DIAGNOSTIC".to_owned()]);
        // 未配置时明确报错
        assert!(diagnose(&[], &file, &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_frame_parses_content_length_frames() {
        let data = b"Content-Length: 15\r\n\r\n{\"method\":\"hi\"}\n";
        let mut reader = BufReader::new(&data[..]);
        let v = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(v["method"], "hi");
        // 尾部只剩一个换行字节，不构成完整帧
        let tail = read_frame(&mut reader);
        assert!(tail.is_err() || tail.ok() == Some(None));
    }

    #[test]
    fn lsp_diagnostics_tool_is_callable_through_registry() {
        use crate::tools::Registry;
        let dir = std::env::temp_dir().join(format!("jita-lsp-tool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let py = dir.join("mock_lsp.py");
        std::fs::write(
            &py,
            r#"import sys, json
def read():
    h = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line: return None
        if line in (b"\r\n", b"\n"): break
        if b":" in line:
            k, v = line.decode().split(":", 1)
            h[k.strip().lower()] = v.strip()
    n = int(h.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(n)) if n else {}
def send(o):
    b = json.dumps(o).encode()
    sys.stdout.buffer.write(b"Content-Length: " + str(len(b)).encode() + b"\r\n\r\n" + b)
    sys.stdout.buffer.flush()
while True:
    r = read()
    if r is None: break
    m = r.get("method")
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": r["id"], "result": {"capabilities": {}}})
    elif m == "textDocument/didOpen":
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {
            "uri": r["params"]["textDocument"]["uri"],
            "diagnostics": [{"severity": 2, "range": {"start": {"line": 2, "character": 0}}, "message": "TOOL DIAGNOSTIC"}]
        }})
    elif m == "shutdown":
        send({"jsonrpc": "2.0", "id": r.get("id"), "result": None})
    elif m == "exit":
        break
"#,
        )
        .unwrap();
        let file = dir.join("a.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let servers = vec![LspServer {
            name: "mock".into(),
            command: vec!["python3".into(), py.display().to_string()],
            extensions: vec![".rs".into()],
            env: BTreeMap::new(),
            initialization: json!({}),
            disabled: false,
        }];
        let mut ctx = crate::tools::ToolContext::new(dir.clone());
        ctx.lsp_servers = std::sync::Arc::new(servers);
        let reg = Registry::all();
        // 工具已注册
        assert!(reg.names().contains(&"lsp-diagnostics".to_owned()));
        let r = reg
            .execute("lsp-diagnostics", &json!({"filePath": "a.rs"}), &ctx)
            .unwrap();
        assert_eq!(r.structured["server"], "mock");
        assert_eq!(r.structured["count"], 1);
        assert!(r.output.contains("TOOL DIAGNOSTIC"), "输出：{}", r.output);
        // 未配置 server 时明确报错，不静默成功
        let empty = crate::tools::ToolContext::new(dir.clone());
        assert!(reg
            .execute("lsp-diagnostics", &json!({"filePath": "a.rs"}), &empty)
            .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
