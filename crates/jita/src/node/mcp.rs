//! `jita mcp serve`：面向 agent 的 stdio MCP 服务（文档 00 第三节）。
//!
//! 每个工具都只构造协议里的 `OperationRequest`，执行语义全部交给
//! [`super::ops::OpExecutor`]。调用方身份固定为 `Actor::Agent`，会话 id 来自
//! `JITA_SESSION_ID`（没有则 `external`）；因此 agent 调 `decide` / `hand_over`
//! 会被 `may_perform` 结构化拒绝，这是设计要求。
//!
//! stdout 只用于 JSON-RPC：执行器启动的 `dev agent-run` 子进程必须把
//! stdout/stderr 重定向到 null，否则会污染协议流。

use anyhow::Result;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, JsonObject,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

use super::ops::OpExecutor;
use jita_protocol::ops::{Actor, Operation, OperationRequest};

/// stdio MCP 服务：一个进程一条 stdio 连接，阻塞操作放到 blocking 线程池。
struct McpServer {
    executor: Arc<OpExecutor>,
    actor: Actor,
}

impl McpServer {
    fn new(executor: Arc<OpExecutor>) -> Self {
        let session_id = std::env::var("JITA_SESSION_ID")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "external".to_owned());
        Self {
            executor,
            actor: Actor::Agent { session_id },
        }
    }
}

impl ServerHandler for McpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("jita", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Jita 本机节点操作。工具输入是 OperationRequest 去掉 actor 后的 JSON，\
                 外加必填 request_id；输出是 OperationResult JSON。\
                 调用方是 agent，decide / hand_over 只能由人执行，会被拒绝。",
            )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, rmcp::model::ErrorData> {
        Ok(ListToolsResult::with_all_items(tool_defs()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, rmcp::model::ErrorData> {
        let name = request.name.to_string();
        let mut args: JsonObject = request.arguments.unwrap_or_default();
        let request_id = match args.remove("request_id") {
            Some(Value::String(id)) if !id.trim().is_empty() => id,
            Some(_) => {
                return Err(rmcp::model::ErrorData::invalid_params(
                    "request_id 必须是非空字符串",
                    None,
                ));
            }
            None => {
                return Err(rmcp::model::ErrorData::invalid_params(
                    "缺少 request_id（幂等键）",
                    None,
                ));
            }
        };

        // `Decision` 在合同里是 `{"decision":"approve"}`；也接受更顺手的
        // 字符串写法，统一成合同形状后再反序列化。
        if name == "decide" {
            if matches!(args.get("decision"), Some(Value::String(_))) {
                let decision = args.remove("decision").unwrap_or(Value::Null);
                args.insert("decision".into(), json!({ "decision": decision }));
            }
        }
        args.insert("op".into(), Value::String(name.clone()));

        let op: Operation = serde_json::from_value(Value::Object(args)).map_err(|e| {
            rmcp::model::ErrorData::invalid_params(
                format!("参数不符合 {} 的操作合同: {e}", name),
                None,
            )
        })?;
        let operation = OperationRequest {
            request_id,
            actor: self.actor.clone(),
            op,
        };

        let executor = self.executor.clone();
        let result = tokio::task::spawn_blocking(move || executor.execute(operation))
            .await
            .map_err(|e| {
                rmcp::model::ErrorData::internal_error(format!("操作执行线程异常退出: {e}"), None)
            })?;
        // 业务失败（Denied / Timeout / NotFound …）是工具结果，不是协议错误：
        // 调用方需要看到结构化 OpError，会话继续。
        let value = serde_json::to_value(&result).map_err(|e| {
            rmcp::model::ErrorData::internal_error(format!("序列化结果失败: {e}"), None)
        })?;
        Ok(CallToolResult::structured(value).into())
    }
}

/// 运行 stdio MCP 服务，直到客户端关闭输入。
pub async fn serve(dir: PathBuf) -> Result<()> {
    let executor = Arc::new(OpExecutor::new(dir));
    let server = McpServer::new(executor)
        .serve(rmcp::transport::stdio())
        .await?;
    server.waiting().await?;
    Ok(())
}

fn schema(value: Value) -> Arc<JsonObject> {
    Arc::new(serde_json::from_value(value).expect("内置工具 schema 必须是 JSON 对象"))
}

fn tool_defs() -> Vec<Tool> {
    vec![
        Tool::new(
            "create_session",
            "新建会话（人或 agent 都可）。参数：title、workspace，可选 parent（子会话）与 agent。\
             沿用会话目录与 .workspace 种子约定，返回 SessionSummary。",
            schema(json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string", "description": "幂等键，重发返回首次结果"},
                    "title": {"type": "string", "description": "会话标题"},
                    "workspace": {"type": "string", "description": "工作区路径"},
                    "parent": {"type": "string", "description": "父会话 id（创建子会话时）"},
                    "agent": {"type": "string", "description": "agent 配置或角色名"}
                },
                "required": ["request_id", "title", "workspace"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            "send_message",
            "给会话发消息并启动/续跑一个回合（人或 agent 都可）。不阻塞调用方。\
             同一会话已有回合在跑时返回 Invalid，不排队；用 wait_for 等 SessionIdle。",
            schema(json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string"},
                    "session_id": {"type": "string"},
                    "text": {"type": "string"}
                },
                "required": ["request_id", "session_id", "text"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            "stop_turn",
            "请求当前回合在一步结束后停止（人或 agent 都可）。先发 SIGINT，15 秒内未退出才 SIGKILL；\
             返回 TurnStopping，其中 graceful / forced / had_active_turn 说明停止方式。\
             没有活动回合时幂等成功。",
            schema(json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string"},
                    "session_id": {"type": "string"}
                },
                "required": ["request_id", "session_id"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            "list_sessions",
            "列出本机会话摘要（人或 agent 都可）。",
            schema(json!({
                "type": "object",
                "properties": {"request_id": {"type": "string"}},
                "required": ["request_id"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            "get_session",
            "读取会话摘要与直接子会话 id（人或 agent 都可）。",
            schema(json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string"},
                    "session_id": {"type": "string"}
                },
                "required": ["request_id", "session_id"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            "list_nodes",
            "列出节点（人或 agent 都可）；单机只返回 local。",
            schema(json!({
                "type": "object",
                "properties": {"request_id": {"type": "string"}},
                "required": ["request_id"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            "decide",
            "批准或拒绝待批准请求（只能由人执行）。agent 调用会被 may_perform 结构化拒绝（Denied）。\
             decision 可写 \"approve\" / \"reject\"，也可写 {\"decision\":\"approve\"}。",
            schema(json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string"},
                    "session_id": {"type": "string"},
                    "intent_key": {"type": "string"},
                    "decision": {
                        "description": "approve 或 reject",
                        "oneOf": [
                            {"type": "string", "enum": ["approve", "reject"]},
                            {"type": "object", "properties": {"decision": {"type": "string"}},
                             "required": ["decision"]}
                        ]
                    }
                },
                "required": ["request_id", "session_id", "intent_key", "decision"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            "hand_over",
            "把会话交接给另一节点（只能由人执行）。单机返回 Unreachable；agent 调用先被拒绝。",
            schema(json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string"},
                    "session_id": {"type": "string"},
                    "to_node": {"type": "string"}
                },
                "required": ["request_id", "session_id", "to_node"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            "discard_fork",
            "丢弃分叉会话 `<会话>-fork<seq>`（只能由人执行；agent 调用被拒）。日志移到 discarded/，不直接删除。",
            schema(json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string"},
                    "session_id": {"type": "string"}
                },
                "required": ["request_id", "session_id"],
                "additionalProperties": false
            })),
        ),
        Tool::new(
            "wait_for",
            "阻塞等待会话条件或 timeout_ms 到期（人或 agent 都可），调用方不需要轮询。\
             到期返回 Timeout。condition 是合同 JSON，例如 \
             {\"condition\":\"session_idle\",\"session_id\":\"s1\"}。",
            schema(json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string"},
                    "condition": {
                        "type": "object",
                        "description": "WaitCondition，例如 session_idle / session_finished / needs_human / any_event_after"
                    },
                    "timeout_ms": {"type": "integer", "minimum": 0}
                },
                "required": ["request_id", "condition", "timeout_ms"],
                "additionalProperties": false
            })),
        ),
    ]
}

/// 仅用于测试：确认工具清单名称稳定。
#[cfg(test)]
mod tests {
    use super::*;
    use jita_protocol::ops::OperationResult;

    #[test]
    fn tool_names_cover_all_operations() {
        let names: Vec<String> = tool_defs()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "create_session",
                "send_message",
                "stop_turn",
                "list_sessions",
                "get_session",
                "list_nodes",
                "decide",
                "hand_over",
                "discard_fork",
                "wait_for",
            ]
        );
    }

    #[test]
    fn decide_string_normalizes_to_contract_shape() {
        let mut args = JsonObject::new();
        args.insert("session_id".into(), json!("s1"));
        args.insert("intent_key".into(), json!("p1"));
        args.insert("decision".into(), json!("approve"));
        let decision = args.remove("decision").unwrap();
        args.insert("decision".into(), json!({"decision": decision}));
        args.insert("op".into(), json!("decide"));
        let op: Operation = serde_json::from_value(Value::Object(args)).unwrap();
        assert!(matches!(
            op,
            Operation::Decide {
                decision: jita_protocol::ops::Decision::Approve,
                ..
            }
        ));
    }

    #[test]
    fn result_serializes_with_contract_tags() {
        let result = OperationResult::Err(jita_protocol::ops::OpError::Timeout { waited_ms: 10 });
        let value = serde_json::to_value(result).unwrap();
        assert_eq!(value["result"], "err");
        assert_eq!(value["value"]["error"], "timeout");
    }
}
