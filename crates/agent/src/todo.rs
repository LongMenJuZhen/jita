//! todo 状态（对齐 opencode `tool/plugin/todo.ts`）。
//! `tools::ToolContext` 持有 `Arc<Mutex<Vec<TodoItem>>>`，这里提供封装与渲染。

use crate::tools::{TodoItem, TodoStatus};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TodoBoard {
    pub items: Vec<TodoItem>,
}

impl TodoBoard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, items: Vec<TodoItem>) {
        self.items = items;
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let done = self
            .items
            .iter()
            .filter(|t| t.status == TodoStatus::Completed)
            .count();
        let active = self
            .items
            .iter()
            .filter(|t| t.status == TodoStatus::InProgress)
            .count();
        (self.items.len(), active, done)
    }

    pub fn render(&self) -> String {
        if self.items.is_empty() {
            return "（待办列表为空）".into();
        }
        self.items
            .iter()
            .map(|t| {
                let mark = match t.status {
                    TodoStatus::Pending => " ",
                    TodoStatus::InProgress => ">",
                    TodoStatus::Completed => "x",
                    TodoStatus::Cancelled => "-",
                };
                format!("[{}] {} ({})", mark, t.content, t.priority)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_counts_and_renders() {
        let mut board = TodoBoard::new();
        board.set(vec![
            TodoItem {
                content: "实现 A".into(),
                status: TodoStatus::InProgress,
                priority: "high".into(),
            },
            TodoItem {
                content: "实现 B".into(),
                status: TodoStatus::Completed,
                priority: "low".into(),
            },
        ]);
        assert_eq!(board.counts(), (2, 1, 1));
        let text = board.render();
        assert!(text.contains("[>] 实现 A"));
        assert!(text.contains("[x] 实现 B"));
    }
}
