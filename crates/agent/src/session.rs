//! 会话增强（对齐 opencode `core/session/{compaction,title,summary}.ts`）。
//! 提供模型提示词 + 确定性 fallback（离线/脚本模式也能压缩、起标题、写摘要）；
//! 有模型时由 jita-session 调用模型，结果写回会话日志。

use crate::definition::builtin_prompt;
use serde_json::Value;

pub const COMPACTION_MARKER: &str = "<compaction>";

/// 文档 15 阶段 I：运行时自动压缩设置（对齐 opencode
/// `SessionCompaction.Settings{auto, buffer, keep, background}`）。
/// `auto` 默认关闭（opt-in），保证既有 M0–M5 门槛的会话记录逐字节不变；
/// 开启后 `load()` 把超出阈值的早期消息折叠成一条摘要，日志仍是唯一真相。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactionSettings {
    /// 是否启用自动压缩
    pub auto: bool,
    /// 触发阈值（当前上下文序列化后的字符数）
    pub max_chars: usize,
    /// 摘要保留的字符预算（buffer = 给后续回合留出的余量）
    pub max_summary_chars: usize,
    /// 尾部保留原文的消息条数
    pub keep: usize,
    /// 是否允许后台预计算（声明式：jita 同步折叠，不做后台协程）
    pub background: bool,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            auto: false,
            max_chars: 80_000,
            max_summary_chars: 8_000,
            keep: 6,
            background: false,
        }
    }
}

impl CompactionSettings {
    /// 从 `config.compaction` 的 JSON 值解析；支持
    /// `{ auto, max_chars, buffer, keep, background }` 与布尔简写。
    pub fn from_value(value: Option<&Value>) -> Self {
        let mut s = Self::default();
        match value {
            Some(Value::Bool(b)) => s.auto = *b,
            Some(Value::Object(m)) => {
                if let Some(v) = m.get("auto").and_then(Value::as_bool) {
                    s.auto = v;
                }
                if let Some(v) = m.get("max_chars").and_then(Value::as_u64) {
                    s.max_chars = v as usize;
                }
                if let Some(v) = m.get("buffer").and_then(Value::as_u64) {
                    s.max_summary_chars = v as usize;
                }
                if let Some(v) = m.get("keep").and_then(Value::as_u64) {
                    s.keep = v as usize;
                }
                if let Some(v) = m.get("background").and_then(Value::as_bool) {
                    s.background = v;
                }
            }
            _ => {}
        }
        s
    }

    /// 环境变量覆盖，便于验收脚本临时开启（`JITA_COMPACT_AUTO` 等）。
    pub fn with_env(mut self) -> Self {
        if let Ok(v) = std::env::var("JITA_COMPACT_AUTO") {
            self.auto = v == "1" || v.eq_ignore_ascii_case("true");
        }
        if let Ok(v) = std::env::var("JITA_COMPACT_MAX_CHARS") {
            if let Ok(n) = v.parse::<usize>() {
                self.max_chars = n;
            }
        }
        if let Ok(v) = std::env::var("JITA_COMPACT_KEEP") {
            if let Ok(n) = v.parse::<usize>() {
                self.keep = n;
            }
        }
        self
    }
}

/// 文档 15 阶段 I：把序列化后的消息文本折叠成模型可见的紧凑视图。
/// 返回 `None` 表示未触发（无需压缩）；`Some(view)` 的第一条是压缩摘要，
/// 其后是尾部 `keep` 条原文。纯函数、确定性，可被 `load()` 每步幂等重放。
pub fn compact_view(texts: &[String], s: &CompactionSettings) -> Option<Vec<String>> {
    if !s.auto {
        return None;
    }
    let total: usize = texts.iter().map(|t| t.chars().count()).sum();
    if total <= s.max_chars || texts.len() <= s.keep + 1 {
        return None;
    }
    let head = &texts[..texts.len() - s.keep];
    let summary = compact(head, s.max_summary_chars);
    let mut view = Vec::with_capacity(s.keep + 1);
    view.push(summary);
    view.extend(texts[texts.len() - s.keep..].iter().cloned());
    Some(view)
}

/// 压缩提示词：把历史消息交给 compaction agent 生成摘要。
pub fn compaction_prompt(messages: &[String]) -> String {
    let body = messages.join("\n---\n");
    format!(
        "{}\n\nSummarize the conversation so far so a new context can continue the work. \
         Keep: decisions, file paths, tool results, unfinished tasks, and exact error messages. \
         Drop: small talk and repeated output.\n\n<conversation>\n{}\n</conversation>",
        builtin_prompt("compaction").unwrap_or("You compact conversation context."),
        body
    )
}

/// 确定性压缩：早期消息折叠成计数摘要，最近若干条原文保留。
pub fn compact(messages: &[String], max_chars: usize) -> String {
    let recent = 6usize;
    let mut out = String::from(COMPACTION_MARKER);
    out.push('\n');
    if messages.len() > recent {
        out.push_str(&format!(
            "[{} 条较早消息已压缩；保留最近 {} 条原文]\n\n",
            messages.len() - recent,
            recent
        ));
    }
    let tail = &messages[messages.len().saturating_sub(recent)..];
    for m in tail {
        let line: String = m.chars().take(2000).collect();
        out.push_str(&line);
        out.push_str("\n---\n");
        if out.chars().count() >= max_chars {
            break;
        }
    }
    let mut out: String = out.chars().take(max_chars).collect();
    out.push_str("\n</compaction>");
    out
}

pub fn title_prompt(first_message: &str) -> String {
    format!(
        "{}\n\n<message>\n{}\n</message>",
        builtin_prompt("title").unwrap_or("Name the conversation in 3-5 words."),
        first_message
    )
}

/// 无模型时的确定性标题（3–5 个词，保持原文语言）。
pub fn title_from(first_message: &str) -> String {
    let cleaned = first_message
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(first_message)
        .trim();
    let words: Vec<&str> = cleaned
        .split(|c: char| c.is_whitespace() || c == '@')
        .filter(|w| !w.is_empty())
        .take(5)
        .collect();
    let mut title = words.join(" ");
    if title.is_empty() {
        title = "Greeting".into();
    }
    if title.chars().count() > 60 {
        title = title.chars().take(60).collect();
    }
    title
}

pub fn summary_prompt(messages: &[String]) -> String {
    format!(
        "{}\n\n<conversation>\n{}\n</conversation>",
        builtin_prompt("summary").unwrap_or("Summarize what was done."),
        messages.join("\n---\n")
    )
}

/// 从工具记录生成 PR 式摘要（确定性 fallback）。
pub fn summary_from(messages: &[String]) -> String {
    let actions: Vec<String> = messages
        .iter()
        .filter(|m| m.contains("write_file") || m.contains("\"tool\":") || m.contains("edit"))
        .take(3)
        .map(|m| m.chars().take(160).collect::<String>())
        .collect();
    if actions.is_empty() {
        "I reviewed the conversation and no file changes were recorded.".into()
    } else {
        format!(
            "I made {} change(s): {}",
            actions.len(),
            actions.join("; ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_keeps_recent_messages_and_marks_older_ones() {
        let msgs: Vec<String> = (0..20).map(|i| format!("message {i}")).collect();
        let compacted = compact(&msgs, 4000);
        assert!(compacted.starts_with(COMPACTION_MARKER));
        assert!(compacted.contains("14 条较早消息已压缩"));
        assert!(compacted.contains("message 19"));
        assert!(!compacted.contains("message 0"));
    }

    #[test]
    fn compaction_is_bounded() {
        let msgs: Vec<String> = (0..100).map(|i| "x".repeat(100).to_string() + &i.to_string()).collect();
        assert!(compact(&msgs, 1000).chars().count() <= 1020);
    }

    #[test]
    fn title_is_three_to_five_words_and_keeps_language() {
        assert_eq!(title_from("修复会话日志的崩溃恢复"), "修复会话日志的崩溃恢复");
        assert_eq!(
            title_from("debug 500 errors in production please"),
            "debug 500 errors in production"
        );
        assert_eq!(title_from(""), "Greeting");
        assert!(title_prompt("hello").contains("name conversations"));
    }

    #[test]
    fn summary_is_pr_style_and_compaction_prompt_has_context() {
        let msgs = vec!["write_file a.txt".into(), "USER hi".into()];
        let s = summary_from(&msgs);
        assert!(s.starts_with("I "));
        assert!(compaction_prompt(&msgs).contains("<conversation>"));
        assert!(summary_prompt(&msgs).contains("pull request"));
    }

    #[test]
    fn compaction_settings_parse_from_config_value() {
        // 布尔简写
        assert!(CompactionSettings::from_value(Some(&serde_json::json!(true))).auto);
        // 完整对象
        let s = CompactionSettings::from_value(Some(&serde_json::json!({
            "auto": true, "max_chars": 500, "buffer": 120, "keep": 2, "background": true
        })));
        assert!(s.auto);
        assert_eq!(s.max_chars, 500);
        assert_eq!(s.max_summary_chars, 120);
        assert_eq!(s.keep, 2);
        assert!(s.background);
        // 缺省：opt-in 关闭
        let d = CompactionSettings::from_value(None);
        assert!(!d.auto);
    }

    #[test]
    fn compact_view_folds_old_messages_but_keeps_recent() {
        let texts: Vec<String> = (0..20)
            .map(|i| format!("message {i} with some padding {}", "x".repeat(40)))
            .collect();
        let mut s = CompactionSettings::default();
        s.auto = true;
        s.max_chars = 200; // 远小于总长，必触发
        s.keep = 3;
        let view = compact_view(&texts, &s).unwrap();
        assert_eq!(view.len(), 4, "摘要 + 尾部 3 条");
        assert!(view[0].starts_with(COMPACTION_MARKER));
        assert!(view[1].contains("message 17"));
        assert!(view[3].contains("message 19"));
        assert!(!view.iter().any(|v| v.contains("message 0 with")), "早期原文不应留在视图");
        // 确定性：同一输入幂等
        assert_eq!(view, compact_view(&texts, &s).unwrap());
        // 关闭时不触发
        s.auto = false;
        assert!(compact_view(&texts, &s).is_none());
        // 阈值内不触发
        s.auto = true;
        s.max_chars = 10_000_000;
        assert!(compact_view(&texts, &s).is_none());
    }
}
