//! 客户端与节点共用的控制面协议（文档 05）。
//!
//! `CommandInbox` / `ClientCommand` 是去重的正确性核心；iroh 直连在 `node`。
//! 通知类型重导出自 `jita-protocol`。

pub mod node;

use jita_protocol::Seq;
use jita_protocol::ops::{Actor, Decision, Operation, OperationRequest};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// 客户端指令；`request_id` 用于 driver 侧去重（重发不会重复执行）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCommand {
    pub request_id: String,
    pub session_id: String,
    pub kind: CommandKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandKind {
    Message(String),
    StopTurn,
    ApproveToolCall { intent_key: String },
    HandOverTo { node: String },
}

impl ClientCommand {
    /// 旧 iroh 控制面指令映射到统一操作合同；直连客户端视为人操作。
    /// 保留 `ClientCommand` 线格式，避免破坏已发布的客户端与测试。
    pub fn into_operation_request(self) -> OperationRequest {
        let session_id = self.session_id;
        let op = match self.kind {
            CommandKind::Message(text) => Operation::SendMessage {
                session_id: session_id.clone(),
                text,
            },
            CommandKind::StopTurn => Operation::StopTurn {
                session_id: session_id.clone(),
            },
            CommandKind::ApproveToolCall { intent_key } => Operation::Decide {
                session_id: session_id.clone(),
                intent_key,
                decision: Decision::Approve,
            },
            CommandKind::HandOverTo { node } => Operation::HandOver {
                session_id: session_id.clone(),
                to_node: node,
            },
        };
        OperationRequest {
            request_id: self.request_id,
            actor: Actor::Human,
            op,
        }
    }
}

/// 所有节点都离线时，客户端只能看到会话列表和各节点最后上报的 seq。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub last_seq: Seq,
    pub driver: Option<String>,
    /// 该会话当前的 epoch（来自日志最后一条记录）
    pub epoch: u64,
}

/// driver 侧收件箱（文档 05「指令怎么送到 driver」）。
///
/// 客户端给每条指令分配 `requestId`；driver 先存进本地收件箱，再按
/// `requestId` 写进会话日志，重复的只保留第一次，所以重发不会重复执行。
/// 交接期间没有 driver 时，SessionDO 先暂存，新 driver 启动后首先取走。
#[derive(Default)]
pub struct CommandInbox {
    seen: BTreeSet<String>,
    pending: BTreeMap<String, ClientCommand>,
}

impl CommandInbox {
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回 true 表示是新指令；重复 `request_id` 直接丢弃。
    pub fn submit(&mut self, cmd: ClientCommand) -> bool {
        if !self.seen.insert(cmd.request_id.clone()) {
            return false;
        }
        self.pending.insert(cmd.request_id.clone(), cmd);
        true
    }

    /// 取走待处理指令（新 driver 接管后首先调用），按 requestId 排序保证确定性。
    pub fn take_pending(&mut self) -> Vec<ClientCommand> {
        let out: Vec<ClientCommand> = self.pending.values().cloned().collect();
        self.pending.clear();
        out
    }

    /// 只取走一条已接收的指令；daemon 用它避免并发连接互相抢 pending。
    pub fn take(&mut self, request_id: &str) -> Option<ClientCommand> {
        self.pending.remove(request_id)
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// 需要用户关注的通知事件（文档 05「通知」：正文只写事件类型，不带会话内容）。
// 通知类型属于协议层（框架核心也要发通知），从 protocol 重导出。
pub use jita_protocol::{Notification, NotificationKind};

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(id: &str, text: &str) -> ClientCommand {
        ClientCommand {
            request_id: id.to_owned(),
            session_id: "s1".to_owned(),
            kind: CommandKind::Message(text.to_owned()),
        }
    }

    #[test]
    fn duplicate_request_id_is_ignored() {
        let mut inbox = CommandInbox::new();
        assert!(inbox.submit(cmd("r1", "继续")));
        assert!(!inbox.submit(cmd("r1", "重复的继续")), "重发不能重复执行");
        assert!(inbox.submit(cmd("r2", "停止")));
        assert_eq!(inbox.len(), 2);
        let taken = inbox.take_pending();
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].request_id, "r1");
        assert_eq!(taken[0].kind, CommandKind::Message("继续".into()));
        assert!(inbox.is_empty());
        // 取走后再收到同一个 requestId 仍视为已见
        assert!(!inbox.submit(cmd("r1", "又来了")));

        // daemon 只取自己连接的那一条，不抢其他连接的 pending。
        assert!(inbox.submit(cmd("r3", "单独取走")));
        assert_eq!(
            inbox.take("r3").map(|c| c.request_id),
            Some("r3".to_owned())
        );
        assert!(inbox.take("r3").is_none());
        assert!(inbox.is_empty());
    }

    #[test]
    fn instructions_survive_handover() {
        let mut inbox = CommandInbox::new();
        inbox.submit(cmd("r1", "交接到 pc"));
        assert_eq!(inbox.len(), 1, "交接期间 SessionDO 暂存指令");
        // 新 driver 启动后首先取走
        let taken = inbox.take_pending();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].request_id, "r1");
    }

    #[test]
    fn notification_body_has_no_session_content() {
        let n = Notification {
            session_id: "secret-session".into(),
            kind: NotificationKind::Failover {
                from: "mac-vm".into(),
                to: "pc".into(),
            },
        };
        assert_eq!(n.body(), "发生替补");
        assert!(!n.body().contains("secret-session"));
    }
}
