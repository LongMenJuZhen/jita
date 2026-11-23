//! 统一操作合同（文档 00 第三节、文档 05）。
//!
//! GUI、CLI、MCP、daemon 都只消费这里定义的类型，不再各自维护一套命令。
//! 本模块只定义请求、结果与权限语义，不执行操作，也不依赖任何运行时。

use serde::{Deserialize, Serialize};

use crate::{Epoch, Record, Seq};

/// 操作者身份。agent 必须标明自己代表哪个会话行动，便于审计与权限判断。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "actor", rename_all = "snake_case")]
pub enum Actor {
    Human,
    Agent { session_id: String },
}

/// 一条操作请求。`request_id` 是幂等键：执行器必须返回首次结果，绝不重复执行。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationRequest {
    pub request_id: String,
    pub actor: Actor,
    pub op: Operation,
}

/// 所有外壳共用的操作集合。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Operation {
    CreateSession {
        title: String,
        workspace: String,
        /// 父会话 id；用于创建并行子会话。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        /// agent 配置或角色名；不是操作者身份。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    SendMessage {
        session_id: String,
        text: String,
    },
    /// 当前这一步结束后停止，不强行杀进程。
    StopTurn {
        session_id: String,
    },
    ListSessions,
    GetSession {
        session_id: String,
    },
    ListNodes,
    Decide {
        session_id: String,
        intent_key: String,
        decision: Decision,
    },
    HandOver {
        session_id: String,
        to_node: String,
    },
    /// 丢弃分叉会话（文档 02「旧 driver 回来了」）：只对 `<会话>-fork<seq>` 有效，
    /// 日志移到 `discarded/` 而不是删除；只能由人执行。
    DiscardFork {
        session_id: String,
    },
    /// 等待必须带截止时间；到期返回 [`OpError::Timeout`]，不能无限挂住。
    WaitFor {
        condition: WaitCondition,
        timeout_ms: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    Approve,
    Reject,
}

/// 可等待的会话事件条件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "condition", rename_all = "snake_case")]
pub enum WaitCondition {
    /// 当前回合结束，且没有新的回合在跑。
    SessionIdle { session_id: String },
    /// 会话进入终态（完成或失败）。
    SessionFinished { session_id: String },
    /// 出现需要人批准的事件；`None` 表示任意会话。
    NeedsHuman {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    /// 该会话出现 seq 大于给定值的新事件。
    AnyEventAfter { session_id: String, seq: Seq },
}

/// 会话列表/详情共用的摘要。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub title: String,
    pub workspace: String,
    /// 父会话 id；根会话为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    pub last_seq: Seq,
    pub epoch: Epoch,
}

/// 分叉会话的命名约定 `<会话>-fork<seq>`（文档 02「旧 driver 回来了」）：
/// 返回原会话 id 和分叉点 seq。
pub fn fork_origin(session_id: &str) -> Option<(&str, Seq)> {
    let (base, seq) = session_id.rsplit_once("-fork")?;
    if base.is_empty() || seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((base, seq.parse().ok()?))
}

/// 单个会话的详情：摘要之外带上直接子会话 id。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDetail {
    #[serde(flatten)]
    pub summary: SessionSummary,
    pub children: Vec<String>,
}

/// 节点列表项。driver/replica 只列会话 id，避免把会话内容带进控制面。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSummary {
    pub node_id: String,
    pub online: bool,
    pub driver_for: Vec<String>,
    pub replica_for: Vec<String>,
}

/// 各操作的结构化返回。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "output", rename_all = "snake_case")]
pub enum OpOutput {
    SessionCreated {
        session: SessionSummary,
    },
    MessageAccepted {
        session_id: String,
        seq: Seq,
    },
    TurnStopping {
        session_id: String,
        /// 子进程在 SIGINT 后自行退出，没有触发 SIGKILL。
        #[serde(default)]
        graceful: bool,
        /// 截止时间内没有退出，执行器已 SIGKILL。
        #[serde(default)]
        forced: bool,
        /// 调用时是否有执行器持有、且仍在运行的回合。
        #[serde(default)]
        had_active_turn: bool,
    },
    Sessions {
        sessions: Vec<SessionSummary>,
    },
    Session {
        session: SessionDetail,
    },
    Nodes {
        nodes: Vec<NodeSummary>,
    },
    DecisionRecorded {
        session_id: String,
        intent_key: String,
        decision: Decision,
        seq: Seq,
    },
    HandedOver {
        session_id: String,
        to_node: String,
    },
    ForkDiscarded {
        session_id: String,
        /// 日志移到了哪里（可以手动找回）
        moved_to: String,
    },
    Event {
        event: Event,
    },
}

/// 机器可读的失败。超时、拒绝、不可达等都不应让会话挂住。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "error", rename_all = "snake_case")]
pub enum OpError {
    Timeout {
        waited_ms: u64,
    },
    Denied {
        reason: String,
    },
    NeedsHuman {
        what: String,
    },
    Unreachable {
        what: String,
    },
    NotFound {
        what: String,
    },
    Invalid {
        reason: String,
    },
    /// `request_id` 已执行过；执行器应据此返回首次结果的引用，不重复执行。
    Duplicate {
        request_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", content = "value", rename_all = "snake_case")]
pub enum OperationResult {
    Ok(OpOutput),
    Err(OpError),
}

/// 会话事件的协议视图。每个事件都带会话 id 与 seq，可直接用于等待和增量订阅。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    NewRecord {
        session_id: String,
        seq: Seq,
        record: Record,
    },
    NeedsHuman {
        session_id: String,
        seq: Seq,
        what: String,
    },
    TurnFinished {
        session_id: String,
        seq: Seq,
    },
    Failover {
        session_id: String,
        seq: Seq,
        from: String,
        to: String,
    },
    /// 模型降级等能力变化；会话继续，但调用方需要知道当前状态。
    Degraded {
        session_id: String,
        seq: Seq,
        reason: String,
    },
    /// 外部操作暂停（例如 coordinator 不可达或正在交接）。
    ExternalOpsPaused {
        session_id: String,
        seq: Seq,
        reason: String,
    },
}

impl Event {
    pub fn session_id(&self) -> &str {
        match self {
            Self::NewRecord { session_id, .. }
            | Self::NeedsHuman { session_id, .. }
            | Self::TurnFinished { session_id, .. }
            | Self::Failover { session_id, .. }
            | Self::Degraded { session_id, .. }
            | Self::ExternalOpsPaused { session_id, .. } => session_id,
        }
    }

    pub fn seq(&self) -> Seq {
        match self {
            Self::NewRecord { seq, .. }
            | Self::NeedsHuman { seq, .. }
            | Self::TurnFinished { seq, .. }
            | Self::Failover { seq, .. }
            | Self::Degraded { seq, .. }
            | Self::ExternalOpsPaused { seq, .. } => *seq,
        }
    }
}

impl Operation {
    /// 是否必须由人决定。批准/拒绝外部操作与主动交接会改变责任归属，
    /// 无人值守时也不能自动放行；调用方应返回 [`OpError::NeedsHuman`]。
    pub fn requires_human(&self) -> bool {
        matches!(self, Self::Decide { .. } | Self::HandOver { .. })
    }
}

/// 纯权限规则。管理者 agent 不能批准自己或下属的外部操作，
/// 否则“需要你批准”形同虚设；交接同样只能由人发起。
pub fn may_perform(actor: &Actor, op: &Operation) -> Result<(), OpError> {
    match (actor, op) {
        (Actor::Human, _) => Ok(()),
        (Actor::Agent { .. }, Operation::Decide { .. }) => Err(OpError::Denied {
            reason: "agent 不能批准或拒绝外部操作；必须由人决定".into(),
        }),
        (Actor::Agent { .. }, Operation::HandOver { .. }) => Err(OpError::Denied {
            reason: "会话交接受责任归属影响，只能由人发起".into(),
        }),
        (Actor::Agent { .. }, Operation::DiscardFork { .. }) => Err(OpError::Denied {
            reason: "丢弃分叉会丢掉旧 driver 没推出去的提交，只能由人决定".into(),
        }),
        (Actor::Agent { .. }, _) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn child_request() -> OperationRequest {
        OperationRequest {
            request_id: "r-create-child".into(),
            actor: Actor::Agent {
                session_id: "parent-1".into(),
            },
            op: Operation::CreateSession {
                title: "子任务".into(),
                workspace: "/tmp/child".into(),
                parent: Some("parent-1".into()),
                agent: Some("worker".into()),
            },
        }
    }

    fn decide() -> Operation {
        Operation::Decide {
            session_id: "s1".into(),
            intent_key: "push-1".into(),
            decision: Decision::Approve,
        }
    }

    #[test]
    fn requests_roundtrip_with_tags() {
        let request = child_request();
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["actor"]["actor"], "agent");
        assert_eq!(json["op"]["op"], "create_session");
        assert_eq!(json["op"]["parent"], "parent-1");
        assert_eq!(
            serde_json::from_value::<OperationRequest>(json).unwrap(),
            request
        );

        let wait = OperationRequest {
            request_id: "r-wait".into(),
            actor: Actor::Human,
            op: Operation::WaitFor {
                condition: WaitCondition::NeedsHuman { session_id: None },
                timeout_ms: 30_000,
            },
        };
        let json = serde_json::to_value(&wait).unwrap();
        assert_eq!(json["actor"]["actor"], "human");
        assert_eq!(json["op"]["condition"]["condition"], "needs_human");
        assert_eq!(json["op"]["timeout_ms"], 30_000);
        assert_eq!(
            serde_json::from_value::<OperationRequest>(json).unwrap(),
            wait
        );
    }

    #[test]
    fn results_and_errors_roundtrip() {
        let detail = SessionDetail {
            summary: SessionSummary {
                session_id: "child-1".into(),
                title: "子任务".into(),
                workspace: "/tmp/child".into(),
                parent: Some("parent-1".into()),
                agent: Some("worker".into()),
                driver: Some("node-a".into()),
                last_seq: 7,
                epoch: 2,
            },
            children: vec!["grandchild-1".into()],
        };
        let result = OperationResult::Ok(OpOutput::Session { session: detail });
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["result"], "ok");
        assert_eq!(json["value"]["session"]["parent"], "parent-1");
        assert_eq!(
            serde_json::from_value::<OperationResult>(json).unwrap(),
            result
        );

        let timeout = OperationResult::Err(OpError::Timeout { waited_ms: 5_000 });
        let json = serde_json::to_value(&timeout).unwrap();
        assert_eq!(json["result"], "err");
        assert_eq!(json["value"]["error"], "timeout");
        assert_eq!(json["value"]["waited_ms"], 5_000);
        assert_eq!(
            serde_json::from_value::<OperationResult>(json).unwrap(),
            timeout
        );
    }

    #[test]
    fn events_roundtrip_with_session_and_seq() {
        let event = Event::NeedsHuman {
            session_id: "s1".into(),
            seq: 9,
            what: "批准 git push".into(),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["event"], "needs_human");
        assert_eq!(json["session_id"], "s1");
        assert_eq!(json["seq"], 9);
        let decoded: Event = serde_json::from_value(json).unwrap();
        assert_eq!(decoded.session_id(), "s1");
        assert_eq!(decoded.seq(), 9);
        assert_eq!(decoded, event);
    }

    #[test]
    fn old_turn_stopping_without_stop_flags_still_decodes() {
        let old = serde_json::json!({
            "result": "ok",
            "value": {"output": "turn_stopping", "session_id": "s1"}
        });
        let result: OperationResult = serde_json::from_value(old).unwrap();
        assert_eq!(
            result,
            OperationResult::Ok(OpOutput::TurnStopping {
                session_id: "s1".into(),
                graceful: false,
                forced: false,
                had_active_turn: false,
            })
        );
    }

    #[test]
    fn only_human_required_operations_are_marked() {
        assert!(decide().requires_human());
        assert!(
            Operation::HandOver {
                session_id: "s1".into(),
                to_node: "node-b".into(),
            }
            .requires_human()
        );
        assert!(!Operation::ListSessions.requires_human());
        assert!(
            !Operation::StopTurn {
                session_id: "s1".into()
            }
            .requires_human()
        );
        assert!(
            !Operation::WaitFor {
                condition: WaitCondition::SessionIdle {
                    session_id: "s1".into(),
                },
                timeout_ms: 1_000,
            }
            .requires_human()
        );
    }

    #[test]
    fn agent_cannot_decide_or_hand_over() {
        let agent = Actor::Agent {
            session_id: "parent-1".into(),
        };
        let denied = may_perform(&agent, &decide()).unwrap_err();
        assert!(matches!(denied, OpError::Denied { .. }));

        let handover = Operation::HandOver {
            session_id: "s1".into(),
            to_node: "node-b".into(),
        };
        assert!(matches!(
            may_perform(&agent, &handover),
            Err(OpError::Denied { .. })
        ));
        assert!(matches!(may_perform(&Actor::Human, &handover), Ok(())));
        assert!(matches!(may_perform(&Actor::Human, &decide()), Ok(())));
    }

    #[test]
    fn agent_can_create_child_session_and_query() {
        let agent = Actor::Agent {
            session_id: "parent-1".into(),
        };
        assert_eq!(may_perform(&agent, &child_request().op), Ok(()));
        assert_eq!(may_perform(&agent, &Operation::ListSessions), Ok(()));
        assert_eq!(
            may_perform(
                &agent,
                &Operation::WaitFor {
                    condition: WaitCondition::SessionFinished {
                        session_id: "child-1".into(),
                    },
                    timeout_ms: 60_000,
                },
            ),
            Ok(())
        );
    }

    #[test]
    fn old_record_without_parent_still_decodes() {
        let old = serde_json::json!({
            "seq": 0,
            "epoch": 1,
            "session_id": "s1",
            "ts_unix_ms": 1,
            "kind": "user_message",
            "payload": {"text": "hi"}
        });
        let record: Record = serde_json::from_value(old).unwrap();
        assert_eq!(record.parent, None);
        assert_eq!(
            serde_json::to_value(crate::RecordKind::UserMessage).unwrap(),
            serde_json::json!("user_message")
        );
    }
}
