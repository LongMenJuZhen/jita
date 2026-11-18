//! 接管时的恢复计划（文档 02「还原」与「外部副作用与重做」）。
//!
//! 接管时**不走** goose-agent 的取消流程，直接从日志加载，让未完成的调用
//! 按重做规则处理。已有完成记录的意图绝不重做 —— 这是「不重复执行」的保证。

use anyhow::Result;
use harness_protocol::{Record, RecordKind, SideEffectClass, Seq};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct RecoveryPlan {
    /// 已有 ToolResult 的 intent_key
    pub completed: BTreeSet<String>,
    /// 只有 ToolIntent、没有 ToolResult 的记录（被打断的调用）
    pub pending: Vec<Record>,
    /// 外部不可核对操作：已通知客户端、等人确认，不再自动重做
    pub awaiting_user: BTreeSet<String>,
    /// 最近一条带 workspace hash 的检查点
    pub last_checkpoint: Option<(Seq, String)>,
    /// 最近一条带浏览器状态 hash B 的记录（文档 03：B 与 T 同批次）
    pub last_browser: Option<(Seq, String)>,
    /// 会话消息（用户 / assistant）
    pub messages: Vec<Record>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedoDecision {
    /// 内部操作：直接重做（工作区已回到检查点，幂等）
    Redo,
    /// 外部可核对：先去远端查，没做过才重做（M3）
    VerifyRemote,
    /// 外部不可核对：不自动重做，通知客户端让人确认（M3）
    AskUser,
}

pub fn decide(intent: &Record) -> RedoDecision {
    match intent.side_effect.unwrap_or(SideEffectClass::Internal) {
        SideEffectClass::Internal => RedoDecision::Redo,
        SideEffectClass::ExternalVerifiable => RedoDecision::VerifyRemote,
        SideEffectClass::ExternalUnverifiable => RedoDecision::AskUser,
    }
}

pub fn plan(records: &[Record]) -> Result<RecoveryPlan> {
    let mut intents: BTreeMap<String, Record> = BTreeMap::new();
    let mut completed = BTreeSet::new();
    let mut last_checkpoint = None;
    let mut last_browser = None;
    let mut awaiting_user = BTreeSet::new();
    let mut messages = Vec::new();

    for r in records {
        match r.kind {
            RecordKind::ToolIntent => {
                if let Some(k) = &r.intent_key {
                    intents.insert(k.clone(), r.clone());
                }
            }
            RecordKind::ToolResult => {
                if let Some(k) = &r.intent_key {
                    completed.insert(k.clone());
                }
                if let Some(t) = &r.workspace {
                    last_checkpoint = Some((r.seq, t.clone()));
                }
                if let Some(b) = &r.browser {
                    last_browser = Some((r.seq, b.clone()));
                }
            }
            RecordKind::Checkpoint => {
                if let Some(t) = &r.workspace {
                    last_checkpoint = Some((r.seq, t.clone()));
                }
                if let Some(b) = &r.browser {
                    last_browser = Some((r.seq, b.clone()));
                }
            }
            RecordKind::ClientInstruction => {
                // AskUser 留下的待确认标记：该意图不再进入 pending，
                // 避免每次重启都重复通知 / 重复重做。
                if let Some(k) = &r.intent_key {
                    awaiting_user.insert(k.clone());
                }
            }
            RecordKind::UserMessage | RecordKind::AssistantMessage => messages.push(r.clone()),
            _ => {}
        }
    }

    let pending = intents
        .into_iter()
        .filter(|(k, _)| !completed.contains(k) && !awaiting_user.contains(k))
        .map(|(_, r)| r)
        .collect();

    Ok(RecoveryPlan {
        completed,
        pending,
        awaiting_user,
        last_checkpoint,
        last_browser,
        messages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rec(seq: Seq, kind: RecordKind, key: Option<&str>, side: Option<SideEffectClass>) -> Record {
        let mut r = Record::new(seq, 0, "s1", 0, kind, json!({}));
        r.intent_key = key.map(str::to_owned);
        r.side_effect = side;
        r
    }

    #[test]
    fn completed_intents_are_never_pending() {
        let records = vec![
            rec(0, RecordKind::ToolIntent, Some("a"), Some(SideEffectClass::Internal)),
            rec(1, RecordKind::ToolResult, Some("a"), None),
            rec(2, RecordKind::ToolIntent, Some("b"), Some(SideEffectClass::Internal)),
        ];
        let p = plan(&records).unwrap();
        assert!(p.completed.contains("a"));
        assert_eq!(p.pending.len(), 1);
        assert_eq!(p.pending[0].intent_key.as_deref(), Some("b"));
    }

    #[test]
    fn redo_rules_follow_side_effect_class() {
        assert_eq!(
            decide(&rec(0, RecordKind::ToolIntent, Some("a"), Some(SideEffectClass::Internal))),
            RedoDecision::Redo
        );
        assert_eq!(
            decide(&rec(0, RecordKind::ToolIntent, Some("a"), Some(SideEffectClass::ExternalVerifiable))),
            RedoDecision::VerifyRemote
        );
        assert_eq!(
            decide(&rec(0, RecordKind::ToolIntent, Some("a"), Some(SideEffectClass::ExternalUnverifiable))),
            RedoDecision::AskUser
        );
    }
}
