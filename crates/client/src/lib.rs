//! 客户端骨架（M5）与控制面协议。
//!
//! 文档 05：原生 Rust 桌面程序（egui + wgpu），第一次启动时像节点一样配对拿到
//! 自己的密钥，之后作为 iroh 节点直连 driver/热备，在本地解密。会话内容不上
//! Cloudflare。egui 界面、通知与浏览器画面串流留到 M5 实现；这里先落地
//! 「指令收件箱 + requestId 去重」这一正确性核心。

pub mod node;
pub mod ui;

use harness_protocol::Seq;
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

/// 所有节点都离线时，客户端只能看到会话列表和各节点最后上报的 seq。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub last_seq: Seq,
    pub driver: Option<String>,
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

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// 需要用户关注的通知事件（文档 05「通知」：正文只写事件类型，不带会话内容）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationKind {
    AgentQuestion,
    ApprovalNeeded,
    TaskDone,
    TaskFailed,
    Failover { from: String, to: String },
    JoinRequest,
    BrowserLoginNeeded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub session_id: String,
    pub kind: NotificationKind,
}

impl Notification {
    /// 通知正文只写事件类型，不带会话内容。
    pub fn body(&self) -> &'static str {
        match self.kind {
            NotificationKind::AgentQuestion => "agent 提问",
            NotificationKind::ApprovalNeeded => "等待批准",
            NotificationKind::TaskDone => "任务完成",
            NotificationKind::TaskFailed => "任务失败",
            NotificationKind::Failover { .. } => "发生替补",
            NotificationKind::JoinRequest => "有新节点申请入池",
            NotificationKind::BrowserLoginNeeded => "浏览器需要人工登录",
        }
    }
}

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
