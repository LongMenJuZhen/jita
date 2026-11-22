//! M1 验收：agent 通过 `jita mcp serve` 能完成 TUI 的全部操作。
//!
//! 测试直接走 stdio JSON-RPC，不经过任何测试专用入口：initialize →
//! tools/list → 新建/发消息/等待/读取/子会话/拒绝/停止/重发幂等/超时。

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn tmp_root(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Value>,
    next_id: u64,
}

impl McpClient {
    fn spawn(dir: &Path, home: &Path) -> Result<Self> {
        let mut child = Command::new(bin())
            .args(["mcp", "serve", "--dir", dir.to_str().unwrap()])
            .env("HOME", home)
            .env("JITA_SESSION_ID", "mcp-parent")
            .env_remove("JITA_AGENT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("启动 jita mcp serve")?;
        let stdin = child.stdin.take().context("MCP stdin")?;
        let stdout = child.stdout.take().context("MCP stdout")?;
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("jita-mcp-test-reader".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if line.trim().is_empty() {
                        continue;
                    }
                    if let Ok(value) = serde_json::from_str::<Value>(&line) {
                        if tx.send(value).is_err() {
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            child,
            stdin,
            rx,
            next_id: 1,
        })
    }

    fn send(&mut self, value: Value) -> Result<()> {
        serde_json::to_writer(&mut self.stdin, &value)?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("等待 MCP 响应超时：{method} (id={id})");
            }
            let value = self
                .rx
                .recv_timeout(left)
                .with_context(|| format!("等待 MCP 响应失败：{method}"))?;
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = value.get("error") {
                    bail!("MCP 协议错误：{method}: {error}");
                }
                return Ok(value);
            }
        }
    }

    fn initialize(&mut self) -> Result<Value> {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "jita-m1-test", "version": "0.1.0"},
            }),
        )?;
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }))?;
        Ok(response)
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}))?;
        let result = response.get("result").context("tools/call 缺少 result")?;
        if let Some(value) = result
            .get("structuredContent")
            .or_else(|| result.get("structured_content"))
        {
            return Ok(value.clone());
        }
        let text = result["content"][0]["text"]
            .as_str()
            .context("tools/call 缺少 structuredContent")?;
        Ok(serde_json::from_str(text).context("解析工具文本结果")?)
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ok_value(result: &Value) -> &Value {
    assert_eq!(result["result"], "ok", "操作应成功：{result}");
    &result["value"]
}

fn user_texts(dir: &Path, session_id: &str) -> Result<Vec<String>> {
    let replay = jita_core::session_log::replay(&jita_core::log_path(dir, session_id))?;
    Ok(replay
        .records
        .iter()
        .filter(|record| record.kind == jita_protocol::RecordKind::UserMessage)
        .filter_map(|record| record.payload["content"][0]["text"].as_str())
        .map(str::to_owned)
        .collect())
}

#[test]
fn m1_mcp_can_do_everything_tui_can() -> Result<()> {
    let root = tmp_root("m1-mcp");
    let sessions = root.join("sessions");
    let workspace = root.join("ws");
    let home = root.join("home");
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&workspace)?;
    std::fs::create_dir_all(&home)?;

    let mut mcp = McpClient::spawn(&sessions, &home)?;
    let initialized = mcp.initialize()?;
    assert!(
        initialized["result"]["serverInfo"]["name"]
            .as_str()
            .is_some_and(|name| name.contains("jita")),
        "initialize 应返回 jita serverInfo：{initialized}"
    );

    let tools = mcp.request("tools/list", json!({}))?;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .context("tools/list 缺少 tools")?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in [
        "create_session",
        "send_message",
        "stop_turn",
        "list_sessions",
        "get_session",
        "list_nodes",
        "decide",
        "hand_over",
        "wait_for",
    ] {
        assert!(
            names.contains(&expected),
            "缺少 MCP 工具 {expected}: {names:?}"
        );
    }

    let created_result = mcp.tool(
        "create_session",
        json!({
            "request_id": "m1-create-parent",
            "title": "MCP Parent",
            "workspace": workspace.display().to_string(),
            "agent": "build",
        }),
    )?;
    let created = ok_value(&created_result);
    let parent_id = created["session"]["session_id"]
        .as_str()
        .context("create_session 缺少 session_id")?
        .to_owned();
    let parent_seq = created["session"]["last_seq"].as_u64().unwrap_or(0);

    let sent = mcp.tool(
        "send_message",
        json!({
            "request_id": "m1-send-parent",
            "session_id": parent_id,
            "text": "脚本模式验收：写一条记录",
        }),
    )?;
    assert_eq!(ok_value(&sent)["output"], "message_accepted");

    let waited = mcp.tool(
        "wait_for",
        json!({
            "request_id": "m1-wait-idle",
            "condition": {"condition": "session_idle", "session_id": parent_id},
            "timeout_ms": 30_000,
        }),
    )?;
    assert_eq!(ok_value(&waited)["event"]["event"], "turn_finished");
    assert_eq!(
        user_texts(&sessions, &parent_id)?,
        vec!["脚本模式验收：写一条记录".to_owned()],
        "SendMessage 的文本必须作为 UserMessage 进入会话历史"
    );

    let second_text = "脚本模式验收：续跑也要留下用户消息";
    let sent_again = mcp.tool(
        "send_message",
        json!({
            "request_id": "m1-send-parent-again",
            "session_id": parent_id,
            "text": second_text,
        }),
    )?;
    assert_eq!(ok_value(&sent_again)["output"], "message_accepted");
    let waited_again = mcp.tool(
        "wait_for",
        json!({
            "request_id": "m1-wait-idle-again",
            "condition": {"condition": "session_idle", "session_id": parent_id},
            "timeout_ms": 30_000,
        }),
    )?;
    assert_eq!(ok_value(&waited_again)["event"]["event"], "turn_finished");
    let texts = user_texts(&sessions, &parent_id)?;
    assert_eq!(
        texts.len(),
        2,
        "两次 SendMessage 应各写一条 UserMessage：{texts:?}"
    );
    assert_eq!(texts[1], second_text, "续跑消息必须进入会话历史：{texts:?}");

    let detail = mcp.tool(
        "get_session",
        json!({"request_id": "m1-get-parent", "session_id": parent_id}),
    )?;
    let detail = ok_value(&detail);
    let last_seq = detail["session"]["last_seq"].as_u64().unwrap_or(0);
    assert!(
        last_seq > parent_seq,
        "回合结束后 get_session 应看到新增记录：before={parent_seq}, after={last_seq}"
    );

    let child = mcp.tool(
        "create_session",
        json!({
            "request_id": "m1-create-child",
            "title": "MCP Child",
            "workspace": workspace.join("child").display().to_string(),
            "parent": parent_id,
            "agent": "build",
        }),
    )?;
    let child_id = ok_value(&child)["session"]["session_id"]
        .as_str()
        .context("子会话缺少 session_id")?
        .to_owned();
    let parent = mcp.tool(
        "get_session",
        json!({"request_id": "m1-get-children", "session_id": parent_id}),
    )?;
    let children = ok_value(&parent)["session"]["children"]
        .as_array()
        .context("get_session 缺少 children")?;
    assert!(
        children.iter().any(|id| id.as_str() == Some(&child_id)),
        "父会话 children 应包含 {child_id}: {children:?}"
    );

    let denied = mcp.tool(
        "decide",
        json!({
            "request_id": "m1-agent-decide",
            "session_id": parent_id,
            "intent_key": "permission-1",
            "decision": "approve",
        }),
    )?;
    assert_eq!(denied["result"], "err");
    assert_eq!(denied["value"]["error"], "denied");

    let handover = mcp.tool(
        "hand_over",
        json!({
            "request_id": "m1-agent-handover",
            "session_id": parent_id,
            "to_node": "other-node",
        }),
    )?;
    assert_eq!(handover["result"], "err");
    assert_eq!(handover["value"]["error"], "denied");

    let nodes = mcp.tool("list_nodes", json!({"request_id": "m1-nodes"}))?;
    assert_eq!(ok_value(&nodes)["nodes"][0]["node_id"], "local");

    let stop_started = Instant::now();
    let stopped = mcp.tool(
        "stop_turn",
        json!({"request_id": "m1-stop", "session_id": child_id}),
    )?;
    assert_eq!(ok_value(&stopped)["output"], "turn_stopping");
    assert!(
        stop_started.elapsed() < Duration::from_secs(20),
        "stop_turn 必须在截止时间内返回"
    );

    let sessions_before = mcp.tool(
        "list_sessions",
        json!({"request_id": "m1-list-before-duplicate"}),
    )?;
    let count_before = ok_value(&sessions_before)["sessions"]
        .as_array()
        .unwrap()
        .len();
    let duplicate = mcp.tool(
        "create_session",
        json!({
            "request_id": "m1-create-parent",
            "title": "不应被重复创建",
            "workspace": workspace.join("duplicate").display().to_string(),
        }),
    )?;
    assert_eq!(
        duplicate, created_result,
        "同一 request_id 必须返回首次 create_session 结果"
    );
    let sessions_after = mcp.tool(
        "list_sessions",
        json!({"request_id": "m1-list-after-duplicate"}),
    )?;
    let count_after = ok_value(&sessions_after)["sessions"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(count_after, count_before, "重发不能产生第二个会话");

    let timeout_started = Instant::now();
    let timeout = mcp.tool(
        "wait_for",
        json!({
            "request_id": "m1-wait-timeout",
            "condition": {"condition": "needs_human", "session_id": child_id},
            "timeout_ms": 200,
        }),
    )?;
    assert_eq!(timeout["result"], "err");
    assert_eq!(timeout["value"]["error"], "timeout");
    assert!(
        timeout_started.elapsed() < Duration::from_secs(5),
        "wait_for 到期必须返回 Timeout，不能挂住"
    );

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
