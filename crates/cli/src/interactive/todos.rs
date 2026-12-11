//! Claude Code-style `/todos` session checklist persisted at `<session_dir>/todos.json`
//! and synchronized live to `claude-hud`'s `todo_progress` indicator.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

const TODOS_FILE: &str = "todos.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    #[serde(alias = "inprogress", alias = "active", alias = "running", alias = "wip")]
    InProgress,
    #[serde(alias = "completed", alias = "finished")]
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(alias = "title", alias = "content")]
    pub text: String,
    pub status: TodoStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoList {
    pub items: Vec<TodoItem>,
}

impl TodoList {
    pub fn load(session_dir: &Path) -> Self {
        let path = session_dir.join(TODOS_FILE);
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, session_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(session_dir)?;
        let path = session_dir.join(TODOS_FILE);
        let tmp = session_dir.join(format!(".{TODOS_FILE}.tmp"));
        let body = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, format!("{body}\n"))?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Returns `Some((done, total))` when at least one todo exists, or `None` when empty.
    pub fn progress(&self) -> Option<(usize, usize)> {
        if self.items.is_empty() {
            return None;
        }
        let done = self
            .items
            .iter()
            .filter(|i| i.status == TodoStatus::Done)
            .count();
        Some((done, self.items.len()))
    }

    pub fn format_plain(&self) -> String {
        if self.items.is_empty() {
            return "No session todos yet.\nUsage: /todos add <task> | /todos done <n> | /todos start <n> | /todos toggle <n> | /todos remove <n> | /todos clear".to_owned();
        }
        let (done, total) = self.progress().unwrap_or((0, 0));
        let mut out = format!("Session Todos ({done}/{total} complete):\n");
        for (idx, item) in self.items.iter().enumerate() {
            let box_glyph = match item.status {
                TodoStatus::Pending => "[ ]",
                TodoStatus::InProgress => "[~]",
                TodoStatus::Done => "[x]",
            };
            let _ = writeln!(out, "  {}. {} {}", idx + 1, box_glyph, item.text);
        }
        out.trim_end().to_owned()
    }
}

fn parse_one_based_index(arg: &str, len: usize) -> Result<usize> {
    let n: usize = arg
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid todo index '{arg}' (expected 1..={len})"))?;
    if n == 0 || n > len {
        bail!("todo index {n} out of range (expected 1..={len})");
    }
    Ok(n - 1)
}

/// Executes `/todos [add|done|start|toggle|remove|clear]` against `<session_dir>/todos.json`,
/// returning `(formatted_output, updated_hud_progress)`.
pub fn execute_todos_slash(
    session_dir: &Path,
    raw_args: Option<&str>,
) -> Result<(String, Option<(usize, usize)>)> {
    let mut list = TodoList::load(session_dir);
    let Some(trimmed) = raw_args.map(str::trim).filter(|s| !s.is_empty()) else {
        let prog = list.progress();
        return Ok((list.format_plain(), prog));
    };
    let (sub, rest) = trimmed
        .split_once(char::is_whitespace)
        .map(|(a, b)| (a.to_ascii_lowercase(), b.trim()))
        .unwrap_or_else(|| (trimmed.to_ascii_lowercase(), ""));

    match sub.as_str() {
        "list" | "ls" => {
            let prog = list.progress();
            return Ok((list.format_plain(), prog));
        }
        "add" | "+" => {
            if rest.is_empty() {
                bail!("usage: /todos add <task>");
            }
            list.items.push(TodoItem {
                id: None,
                text: rest.to_owned(),
                status: TodoStatus::Pending,
                detail: String::new(),
                source: Some("user".to_owned()),
            });
        }
        "done" | "complete" | "check" => {
            let idx = parse_one_based_index(rest, list.items.len())?;
            list.items[idx].status = TodoStatus::Done;
        }
        "start" | "wip" | "progress" => {
            let idx = parse_one_based_index(rest, list.items.len())?;
            list.items[idx].status = TodoStatus::InProgress;
        }
        "toggle" => {
            let idx = parse_one_based_index(rest, list.items.len())?;
            list.items[idx].status = match list.items[idx].status {
                TodoStatus::Done => TodoStatus::Pending,
                TodoStatus::Pending | TodoStatus::InProgress => TodoStatus::Done,
            };
        }
        "remove" | "rm" | "del" | "delete" => {
            let idx = parse_one_based_index(rest, list.items.len())?;
            list.items.remove(idx);
        }
        "clear" => {
            list.items.clear();
        }
        _ => bail!(
            "unknown /todos action '{sub}'; expected list | add <task> | start <n> | done <n> | toggle <n> | remove <n> | clear"
        ),
    }

    list.save(session_dir)?;
    let prog = list.progress();
    Ok((list.format_plain(), prog))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todos_add_start_done_toggle_remove_and_clear_persist_with_hud_progress() {
        let dir = std::env::temp_dir().join(format!("qioqio_todos_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (empty, prog0) = execute_todos_slash(&dir, None).unwrap();
        assert!(empty.contains("No session todos"));
        assert_eq!(prog0, None);

        let (_, p1) = execute_todos_slash(&dir, Some("add Write unit tests")).unwrap();
        assert_eq!(p1, Some((0, 1)));
        let (_, p2) = execute_todos_slash(&dir, Some("add Fix clippy warnings")).unwrap();
        assert_eq!(p2, Some((0, 2)));

        let (s3, p3) = execute_todos_slash(&dir, Some("start 1")).unwrap();
        assert!(s3.contains("1. [~] Write unit tests"), "{s3}");
        assert_eq!(p3, Some((0, 2)));

        let (s4, p4) = execute_todos_slash(&dir, Some("done 1")).unwrap();
        assert!(s4.contains("1. [x] Write unit tests"), "{s4}");
        assert_eq!(p4, Some((1, 2)));

        let (_, p5) = execute_todos_slash(&dir, Some("toggle 2")).unwrap();
        assert_eq!(p5, Some((2, 2)));

        let (_, p6) = execute_todos_slash(&dir, Some("remove 1")).unwrap();
        assert_eq!(p6, Some((1, 1)));

        let (_, p7) = execute_todos_slash(&dir, Some("clear")).unwrap();
        assert_eq!(p7, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
