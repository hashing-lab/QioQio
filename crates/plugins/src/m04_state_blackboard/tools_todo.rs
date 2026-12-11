//! Native Agent `todo` 工具：读写当前会话待办清单（`<session_dir>/todos.json` + Blackboard `core:task_plan`），
//! 与 CLI `/todos`、HUD 进度条及 Desktop 摘要面板实时双向同步。

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use fs2::FileExt;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore, CoreError,
    CoreResult, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::tools_plan::TASK_PLAN_BLACKBOARD_KEY;

pub const TODOS_FILE_NAME: &str = "todos.json";
const MAX_TODO_ITEMS: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionTodoStatus {
    #[default]
    Pending,
    #[serde(alias = "inprogress", alias = "active", alias = "running", alias = "wip")]
    InProgress,
    #[serde(alias = "completed", alias = "finished")]
    Done,
}

impl SessionTodoStatus {
    pub fn parse_loose(raw: Option<&str>) -> Self {
        match raw
            .map(str::trim)
            .unwrap_or("pending")
            .to_ascii_lowercase()
            .as_str()
        {
            "in_progress" | "inprogress" | "active" | "running" | "wip" => Self::InProgress,
            "done" | "completed" | "finished" => Self::Done,
            _ => Self::Pending,
        }
    }

    pub const fn as_plan_status(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "completed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTodoItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(alias = "title", alias = "content")]
    pub text: String,
    #[serde(default)]
    pub status: SessionTodoStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTodoList {
    #[serde(default)]
    pub items: Vec<SessionTodoItem>,
}

impl SessionTodoList {
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let mut done = 0;
        let mut in_progress = 0;
        let mut pending = 0;
        for item in &self.items {
            match item.status {
                SessionTodoStatus::Done => done += 1,
                SessionTodoStatus::InProgress => in_progress += 1,
                SessionTodoStatus::Pending => pending += 1,
            }
        }
        (done, in_progress, pending, self.items.len())
    }

    pub fn progress(&self) -> Option<(usize, usize)> {
        if self.items.is_empty() {
            return None;
        }
        let (done, _, _, total) = self.counts();
        Some((done, total))
    }

    pub fn ensure_ids(&mut self) {
        for (idx, item) in self.items.iter_mut().enumerate() {
            let empty = item.id.as_deref().map(str::trim).is_none_or(str::is_empty);
            if empty {
                item.id = Some(format!("todo-{}", idx + 1));
            }
        }
    }

    pub fn current_task_title(&self) -> Option<String> {
        self.items
            .iter()
            .find(|i| i.status == SessionTodoStatus::InProgress)
            .map(|i| i.text.clone())
    }

    pub fn to_steps_json(&self) -> Vec<Value> {
        self.items
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let id = item
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("todo-{}", idx + 1));
                let mut obj = json!({
                    "id": id,
                    "title": item.text,
                    "status": item.status.as_plan_status(),
                    "detail": item.detail,
                });
                if let Some(src) = item.source.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && let Some(map) = obj.as_object_mut()
                {
                    map.insert("source".to_owned(), json!(src));
                }
                obj
            })
            .collect()
    }
}

fn todos_lock_file(session_dir: &Path) -> CoreResult<File> {
    std::fs::create_dir_all(session_dir)
        .map_err(|e| CoreError::tool("todo", format!("create session dir failed: {e}")))?;
    let lock_path = session_dir.join(format!(".{TODOS_FILE_NAME}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| CoreError::tool("todo", format!("open todos lock failed: {e}")))?;
    file.lock_exclusive()
        .map_err(|e| CoreError::tool("todo", format!("lock todos file failed: {e}")))?;
    Ok(file)
}

/// Reads `<session_dir>/todos.json` if it exists; returns `None` when the file is absent.
pub fn read_session_todos_file(session_dir: &Path) -> Option<SessionTodoList> {
    let path = session_dir.join(TODOS_FILE_NAME);
    let raw = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str::<SessionTodoList>(&raw).ok()
}

/// Atomically persists `<session_dir>/todos.json` under an exclusive file lock.
pub fn save_session_todos_file(session_dir: &Path, list: &SessionTodoList) -> CoreResult<()> {
    let _lock = todos_lock_file(session_dir)?;
    let path = session_dir.join(TODOS_FILE_NAME);
    let tmp = session_dir.join(format!(".{TODOS_FILE_NAME}.{}.tmp", Uuid::new_v4()));
    let body = serde_json::to_string_pretty(list)
        .map_err(|e| CoreError::tool("todo", format!("serialize todos failed: {e}")))?;
    {
        let mut f = File::create(&tmp)
            .map_err(|e| CoreError::tool("todo", format!("create temp todos file failed: {e}")))?;
        f.write_all(body.as_bytes())
            .and_then(|_| f.write_all(b"\n"))
            .and_then(|_| f.sync_all())
            .map_err(|e| CoreError::tool("todo", format!("write temp todos file failed: {e}")))?;
    }
    std::fs::rename(&tmp, &path)
        .map_err(|e| CoreError::tool("todo", format!("rename todos file failed: {e}")))?;
    Ok(())
}

/// Mirrors `update_plan` steps into `<session_dir>/todos.json`, preserving user-authored todos.
pub fn sync_plan_steps_to_session_todos(session_dir: &Path, steps: &[Value]) -> CoreResult<()> {
    let existing = read_session_todos_file(session_dir).unwrap_or_default();
    let mut merged: Vec<SessionTodoItem> = Vec::new();
    for (idx, step) in steps.iter().take(MAX_TODO_ITEMS).enumerate() {
        let Some(text) = step
            .get("title")
            .or_else(|| step.get("content"))
            .or_else(|| step.get("text"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let id = step
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("step-{}", idx + 1));
        let status = SessionTodoStatus::parse_loose(step.get("status").and_then(Value::as_str));
        let detail = step
            .get("detail")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        merged.push(SessionTodoItem {
            id: Some(id),
            text: text.to_owned(),
            status,
            detail,
            source: Some("agent".to_owned()),
        });
    }
    for item in existing.items {
        if item.source.as_deref() == Some("user")
            && !merged.iter().any(|m| {
                (item.id.is_some() && m.id == item.id) || m.text.eq_ignore_ascii_case(&item.text)
            })
        {
            merged.push(item);
        }
    }
    let mut list = SessionTodoList { items: merged };
    list.ensure_ids();
    save_session_todos_file(session_dir, &list)
}

pub struct TodoTool {
    store: Arc<dyn BlackboardStore>,
    session_dir: Option<PathBuf>,
}

impl TodoTool {
    pub fn new(store: Arc<dyn BlackboardStore>) -> Self {
        Self {
            store,
            session_dir: None,
        }
    }

    pub fn with_session_dir(store: Arc<dyn BlackboardStore>, session_dir: Option<PathBuf>) -> Self {
        Self { store, session_dir }
    }
}

fn parse_steps_from_blackboard(value: &Value) -> SessionTodoList {
    let mut items = Vec::new();
    if let Some(arr) = value
        .get("steps")
        .or_else(|| value.get("todos"))
        .and_then(Value::as_array)
    {
        for (idx, item) in arr.iter().take(MAX_TODO_ITEMS).enumerate() {
            let Some(text) = item
                .get("title")
                .or_else(|| item.get("content"))
                .or_else(|| item.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("todo-{}", idx + 1));
            let status = SessionTodoStatus::parse_loose(item.get("status").and_then(Value::as_str));
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let source = item
                .get("source")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            items.push(SessionTodoItem {
                id: Some(id),
                text: text.to_owned(),
                status,
                detail,
                source,
            });
        }
    }
    SessionTodoList { items }
}

fn locate_todo_index(list: &SessionTodoList, args: &Value) -> CoreResult<usize> {
    if list.items.is_empty() {
        return Err(CoreError::tool("todo", "todo list is currently empty"));
    }
    if let Some(id) = args
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(pos) = list
            .items
            .iter()
            .position(|i| i.id.as_deref() == Some(id))
        {
            return Ok(pos);
        }
        return Err(CoreError::tool("todo", format!("todo id '{id}' not found")));
    }
    if let Some(idx) = args.get("index").and_then(Value::as_u64) {
        let idx = idx as usize;
        if idx == 0 || idx > list.items.len() {
            return Err(CoreError::tool(
                "todo",
                format!("todo index {idx} out of range (expected 1..={})", list.items.len()),
            ));
        }
        return Ok(idx - 1);
    }
    if let Some(needle) = args
        .get("match")
        .or_else(|| args.get("title"))
        .or_else(|| args.get("content"))
        .or_else(|| args.get("text"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(pos) = list
            .items
            .iter()
            .position(|i| i.text.eq_ignore_ascii_case(needle))
        {
            return Ok(pos);
        }
        return Err(CoreError::tool(
            "todo",
            format!("no todo matching '{needle}' found"),
        ));
    }
    Err(CoreError::tool(
        "todo",
        "provide 'id', 1-based 'index', or 'match' to identify the target todo item",
    ))
}

fn infer_action(args: &Value) -> String {
    if let Some(raw) = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return raw.to_ascii_lowercase();
    }
    if args
        .get("todos")
        .or_else(|| args.get("items"))
        .or_else(|| args.get("steps"))
        .is_some_and(Value::is_array)
    {
        return "write".to_owned();
    }
    if args
        .get("content")
        .or_else(|| args.get("title"))
        .or_else(|| args.get("text"))
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        return "add".to_owned();
    }
    "read".to_owned()
}

pub(crate) async fn exec_todo(
    store: &dyn BlackboardStore,
    session_dir: Option<&Path>,
    args: &Value,
    author: &AgentId,
) -> CoreResult<ToolOutput> {
    let existing_bb = store.read(TASK_PLAN_BLACKBOARD_KEY).await?;
    let existing_milestones: Vec<Value> = existing_bb
        .as_ref()
        .and_then(|e| e.value.get("milestones"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut list = if let Some(dir) = session_dir
        && let Some(file_list) = read_session_todos_file(dir)
    {
        file_list
    } else if let Some(ref entry) = existing_bb {
        parse_steps_from_blackboard(&entry.value)
    } else {
        SessionTodoList::default()
    };
    list.ensure_ids();

    let action = infer_action(args);
    let mut mutated = false;

    match action.as_str() {
        "read" | "list" | "get" => {}
        "write" | "replace" | "set" => {
            let arr = args
                .get("todos")
                .or_else(|| args.get("items"))
                .or_else(|| args.get("steps"))
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    CoreError::tool("todo", "action 'write' requires a 'todos' array")
                })?;
            let previous = list.items.clone();
            let mut next_items = Vec::new();
            for (idx, item) in arr.iter().take(MAX_TODO_ITEMS).enumerate() {
                let text = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        item.get("content")
                            .or_else(|| item.get("title"))
                            .or_else(|| item.get("text"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });
                let Some(text) = text else { continue };
                let explicit_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let matched_prev = previous.iter().find(|p| {
                    (explicit_id.is_some() && p.id == explicit_id)
                        || p.text.eq_ignore_ascii_case(text)
                });
                let id = explicit_id
                    .or_else(|| matched_prev.and_then(|p| p.id.clone()))
                    .unwrap_or_else(|| format!("todo-{}", idx + 1));
                let status =
                    SessionTodoStatus::parse_loose(item.get("status").and_then(Value::as_str));
                let detail = item
                    .get("detail")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        matched_prev.map(|p| p.detail.clone()).unwrap_or_default()
                    });
                let source = item
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| matched_prev.and_then(|p| p.source.clone()))
                    .or_else(|| Some("agent".to_owned()));
                next_items.push(SessionTodoItem {
                    id: Some(id),
                    text: text.to_owned(),
                    status,
                    detail,
                    source,
                });
            }
            list.items = next_items;
            mutated = true;
        }
        "add" | "create" | "append" => {
            if list.items.len() >= MAX_TODO_ITEMS {
                return Err(CoreError::tool(
                    "todo",
                    format!("todo list reached maximum limit ({MAX_TODO_ITEMS})"),
                ));
            }
            let text = args
                .get("content")
                .or_else(|| args.get("title"))
                .or_else(|| args.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::tool("todo", "action 'add' requires non-empty 'content' or 'title'")
                })?;
            let status =
                SessionTodoStatus::parse_loose(args.get("status").and_then(Value::as_str));
            if status == SessionTodoStatus::InProgress {
                for item in &mut list.items {
                    if item.status == SessionTodoStatus::InProgress {
                        item.status = SessionTodoStatus::Pending;
                    }
                }
            }
            let detail = args
                .get("detail")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("todo-{}", &Uuid::new_v4().to_string()[..8]));
            list.items.push(SessionTodoItem {
                id: Some(id),
                text: text.to_owned(),
                status,
                detail,
                source: Some("agent".to_owned()),
            });
            mutated = true;
        }
        "update" | "edit" | "set_status" => {
            let idx = locate_todo_index(&list, args)?;
            if let Some(new_status_raw) = args.get("status").and_then(Value::as_str) {
                let new_status = SessionTodoStatus::parse_loose(Some(new_status_raw));
                if new_status == SessionTodoStatus::InProgress {
                    for (i, item) in list.items.iter_mut().enumerate() {
                        if i != idx && item.status == SessionTodoStatus::InProgress {
                            item.status = SessionTodoStatus::Pending;
                        }
                    }
                }
                list.items[idx].status = new_status;
            }
            if let Some(new_text) = args
                .get("content")
                .or_else(|| args.get("title"))
                .or_else(|| args.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && (args.get("id").is_some() || args.get("index").is_some() || args.get("match").is_some())
            {
                list.items[idx].text = new_text.to_owned();
            }
            if let Some(new_detail) = args.get("detail").and_then(Value::as_str) {
                list.items[idx].detail = new_detail.trim().to_owned();
            }
            mutated = true;
        }
        "start" | "wip" => {
            let idx = locate_todo_index(&list, args)?;
            for (i, item) in list.items.iter_mut().enumerate() {
                if i == idx {
                    item.status = SessionTodoStatus::InProgress;
                } else if item.status == SessionTodoStatus::InProgress {
                    item.status = SessionTodoStatus::Pending;
                }
            }
            mutated = true;
        }
        "done" | "complete" | "check" => {
            let idx = locate_todo_index(&list, args)?;
            list.items[idx].status = SessionTodoStatus::Done;
            mutated = true;
        }
        "toggle" => {
            let idx = locate_todo_index(&list, args)?;
            list.items[idx].status = match list.items[idx].status {
                SessionTodoStatus::Done => SessionTodoStatus::Pending,
                SessionTodoStatus::Pending | SessionTodoStatus::InProgress => {
                    SessionTodoStatus::Done
                }
            };
            mutated = true;
        }
        "remove" | "rm" | "delete" => {
            let idx = locate_todo_index(&list, args)?;
            list.items.remove(idx);
            mutated = true;
        }
        "clear" => {
            let completed_only = args
                .get("completed_only")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || matches!(
                    args.get("scope").and_then(Value::as_str).map(str::trim),
                    Some("completed" | "done")
                );
            if completed_only {
                list.items.retain(|i| i.status != SessionTodoStatus::Done);
            } else {
                list.items.clear();
            }
            mutated = true;
        }
        other => {
            return Err(CoreError::tool(
                "todo",
                format!(
                    "unknown action '{other}'; expected read | write | add | update | start | done | toggle | remove | clear"
                ),
            ));
        }
    }

    list.ensure_ids();
    let current_task = list.current_task_title();
    let steps_json = list.to_steps_json();
    let (done, in_progress, pending, total) = list.counts();

    let mut bb_version: Option<u64> = None;
    if mutated {
        if let Some(dir) = session_dir {
            save_session_todos_file(dir, &list)?;
        }
        let bb_payload = json!({
            "current_task": current_task,
            "steps": steps_json,
            "milestones": existing_milestones,
        });
        let entry = BlackboardEntry::new(
            TASK_PLAN_BLACKBOARD_KEY,
            BlackboardLayer::Working,
            BlackboardEntryKind::Finding,
            bb_payload,
            author.clone(),
        );
        bb_version = Some(store.write(entry).await?);
    }

    let payload = json!({
        "action": action,
        "replace_all": mutated,
        "current_task": current_task,
        "todos": steps_json,
        "milestones": existing_milestones,
        "progress": {
            "done": done,
            "in_progress": in_progress,
            "pending": pending,
            "total": total,
        },
    });
    let mut out = ToolOutput::ok(serde_json::to_string(&payload)?)
        .with_metadata("action", json!(action))
        .with_metadata("done", json!(done))
        .with_metadata("total", json!(total))
        .with_metadata("replace_all", json!(mutated));
    if let Some(v) = bb_version {
        out = out
            .with_metadata("key", json!(TASK_PLAN_BLACKBOARD_KEY))
            .with_metadata("version", json!(v));
    }
    Ok(out)
}

#[async_trait]
impl Tool for TodoTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo".to_owned(),
            description: "Read and maintain the live session todo checklist shown in the user's Summary Panel and CLI HUD. Use for multi-step work (3+ steps) to track pending, in_progress, and completed items; skip for trivial single-step replies. Actions: read (default), write (replace full 'todos' array), add, update, start, done, toggle, remove, clear.".to_owned(),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                (
                    "properties".to_owned(),
                    json!({
                        "action": {
                            "type": "string",
                            "enum": ["read", "write", "add", "update", "start", "done", "toggle", "remove", "clear"],
                            "description": "Operation to perform. Defaults to 'write' when 'todos' is supplied, 'add' when 'content'/'title' is supplied, otherwise 'read'."
                        },
                        "todos": {
                            "type": "array",
                            "description": "Full ordered todo list for action='write'.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "content": { "type": "string", "description": "Short imperative task description." },
                                    "title": { "type": "string", "description": "Alias for content." },
                                    "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] },
                                    "detail": { "type": "string" }
                                }
                            }
                        },
                        "id": { "type": "string", "description": "Target todo ID for update/start/done/toggle/remove." },
                        "index": { "type": "integer", "minimum": 1, "description": "1-based index of the target todo item." },
                        "match": { "type": "string", "description": "Exact (case-insensitive) text match for the target todo item." },
                        "content": { "type": "string", "description": "Todo text for action='add' or 'update'." },
                        "title": { "type": "string", "description": "Alias for content." },
                        "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] },
                        "detail": { "type": "string", "description": "Optional secondary note shown under Current Task." },
                        "completed_only": { "type": "boolean", "description": "For action='clear', remove only completed items when true." }
                    }),
                ),
            ]),
            read_only: false,
            deferred: false,
            tags: vec!["todo".to_owned(), "plan".to_owned(), "summary".to_owned()],
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let env_dir = ctx
            .env
            .get("QIOQIO_SESSION_DIR")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let dir = self.session_dir.as_deref().or(env_dir.as_deref());
        exec_todo(self.store.as_ref(), dir, &args, &ctx.agent_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::InMemoryBlackboardStore;
    use tempfile::tempdir;

    #[tokio::test]
    async fn todo_tool_full_lifecycle_syncs_file_and_blackboard_preserving_milestones() {
        let dir = tempdir().unwrap();
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("worker");

        // Seed an existing milestone on blackboard and a user todo in todos.json
        store
            .write(BlackboardEntry::new(
                TASK_PLAN_BLACKBOARD_KEY,
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                json!({
                    "current_task": null,
                    "steps": [],
                    "milestones": [{ "id": "ms-1", "title": "Ship v1", "status": "active" }]
                }),
                author.clone(),
            ))
            .await
            .unwrap();
        save_session_todos_file(
            dir.path(),
            &SessionTodoList {
                items: vec![SessionTodoItem {
                    id: Some("user-1".to_owned()),
                    text: "Check changelog".to_owned(),
                    status: SessionTodoStatus::Pending,
                    detail: String::new(),
                    source: Some("user".to_owned()),
                }],
            },
        )
        .unwrap();

        // 1. Read sees user todo from todos.json
        let read_out = exec_todo(&store, Some(dir.path()), &json!({}), &author)
            .await
            .unwrap();
        let read_val: Value = serde_json::from_str(&read_out.content).unwrap();
        assert_eq!(read_val["action"], json!("read"));
        assert_eq!(read_val["replace_all"], json!(false));
        assert_eq!(read_val["todos"].as_array().unwrap().len(), 1);
        assert_eq!(read_val["todos"][0]["source"], json!("user"));

        // 2. Write full list (preserving user-1 source when kept)
        let write_out = exec_todo(
            &store,
            Some(dir.path()),
            &json!({
                "todos": [
                    { "id": "user-1", "content": "Check changelog", "status": "completed" },
                    { "id": "t-2", "content": "Implement todo tool", "status": "in_progress", "detail": "tools_todo.rs" },
                    { "id": "t-3", "content": "Add UI tests", "status": "pending" }
                ]
            }),
            &author,
        )
        .await
        .unwrap();
        let write_val: Value = serde_json::from_str(&write_out.content).unwrap();
        assert_eq!(write_val["action"], json!("write"));
        assert_eq!(write_val["replace_all"], json!(true));
        assert_eq!(write_val["current_task"], json!("Implement todo tool"));
        assert_eq!(write_val["progress"]["done"], json!(1));
        assert_eq!(write_val["progress"]["in_progress"], json!(1));
        assert_eq!(write_val["progress"]["pending"], json!(1));
        assert_eq!(write_val["progress"]["total"], json!(3));
        assert_eq!(write_val["todos"][0]["source"], json!("user"));
        assert_eq!(write_val["milestones"][0]["title"], json!("Ship v1"));

        // Verify persisted to todos.json and blackboard
        let disk = read_session_todos_file(dir.path()).unwrap();
        assert_eq!(disk.items.len(), 3);
        assert_eq!(disk.items[0].status, SessionTodoStatus::Done);
        let bb = store.read(TASK_PLAN_BLACKBOARD_KEY).await.unwrap().unwrap();
        assert_eq!(bb.value["milestones"][0]["title"], json!("Ship v1"));
        assert_eq!(bb.value["steps"].as_array().unwrap().len(), 3);

        // 3. Incremental start / done / add / remove / clear completed
        exec_todo(&store, Some(dir.path()), &json!({ "action": "done", "id": "t-2" }), &author)
            .await
            .unwrap();
        let start_out = exec_todo(
            &store,
            Some(dir.path()),
            &json!({ "action": "start", "index": 3 }),
            &author,
        )
        .await
        .unwrap();
        let start_val: Value = serde_json::from_str(&start_out.content).unwrap();
        assert_eq!(start_val["current_task"], json!("Add UI tests"));
        assert_eq!(start_val["progress"]["done"], json!(2));

        let clear_done = exec_todo(
            &store,
            Some(dir.path()),
            &json!({ "action": "clear", "completed_only": true }),
            &author,
        )
        .await
        .unwrap();
        let clear_val: Value = serde_json::from_str(&clear_done.content).unwrap();
        assert_eq!(clear_val["todos"].as_array().unwrap().len(), 1);
        assert_eq!(clear_val["todos"][0]["title"], json!("Add UI tests"));
    }
}
