//! 会话增强（对齐 opencode `core/session/{compaction,title,summary}.ts`）。
//! 提供模型提示词 + 确定性 fallback（离线/脚本模式也能压缩、起标题、写摘要）；
//! 有模型时由 jita-session 调用模型，结果写回会话日志。

use crate::definition::builtin_prompt;

pub const COMPACTION_MARKER: &str = "<compaction>";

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
}
