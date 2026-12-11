//! Native Agent `update_plan` 工具：将结构化当前任务、下一步计划与里程碑写入 Blackboard (`core:task_plan`)，
//! 并返回标准化 JSON 载荷供 `stream-json` 与 Desktop 摘要面板实时消费。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore, CoreError,
    CoreResult, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::{Value, json};

pub const TASK_PLAN_BLACKBOARD_KEY: &str = "core:task_plan";

pub struct UpdatePlanTool {
    store: Arc<dyn BlackboardStore>,
    session_dir: Option<PathBuf>,
}

impl UpdatePlanTool {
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

fn normalize_step_status(raw: Option<&str>) -> &'static str {
    match raw
        .map(str::trim)
        .unwrap_or("pending")
        .to_ascii_lowercase()
        .as_str()
    {
        "in_progress" | "active" | "running" | "wip" => "in_progress",
        "completed" | "done" | "finished" => "completed",
        _ => "pending",
    }
}

fn normalize_milestone_status(raw: Option<&str>) -> &'static str {
    match raw
        .map(str::trim)
        .unwrap_or("planned")
        .to_ascii_lowercase()
        .as_str()
    {
        "active" | "in_progress" => "active",
        "reached" | "completed" | "done" => "reached",
        _ => "planned",
    }
}

#[cfg(test)]
pub(crate) async fn exec_update_plan(
    store: &dyn BlackboardStore,
    args: &Value,
    author: &AgentId,
) -> CoreResult<ToolOutput> {
    exec_update_plan_with_session(store, None, args, author).await
}

pub(crate) async fn exec_update_plan_with_session(
    store: &dyn BlackboardStore,
    session_dir: Option<&Path>,
    args: &Value,
    author: &AgentId,
) -> CoreResult<ToolOutput> {
    let current_task = args
        .get("current_task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut steps = Vec::new();
    if let Some(arr) = args.get("steps").and_then(Value::as_array) {
        for (idx, item) in arr.iter().take(64).enumerate() {
            let title = item
                .get("title")
                .or_else(|| item.get("content"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(title) = title else { continue };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("step-{}", idx + 1));
            let status = normalize_step_status(item.get("status").and_then(Value::as_str));
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            steps.push(json!({
                "id": id,
                "title": title,
                "status": status,
                "detail": detail,
            }));
        }
    }

    let mut milestones = Vec::new();
    if let Some(arr) = args.get("milestones").and_then(Value::as_array) {
        for (idx, item) in arr.iter().take(32).enumerate() {
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(title) = title else { continue };
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("ms-{}", idx + 1));
            let status = normalize_milestone_status(item.get("status").and_then(Value::as_str));
            milestones.push(json!({
                "id": id,
                "title": title,
                "status": status,
            }));
        }
    }

    if current_task.is_none() && steps.is_empty() && milestones.is_empty() {
        return Err(CoreError::tool(
            "update_plan",
            "provide at least one of 'current_task', 'steps', or 'milestones'",
        ));
    }

    let payload = json!({
        "current_task": current_task,
        "steps": steps,
        "milestones": milestones,
    });

    let entry = BlackboardEntry::new(
        TASK_PLAN_BLACKBOARD_KEY,
        BlackboardLayer::Working,
        BlackboardEntryKind::Finding,
        payload.clone(),
        author.clone(),
    );
    let version = store.write(entry).await?;
    if let Some(dir) = session_dir
        && !steps.is_empty()
    {
        let _ = super::tools_todo::sync_plan_steps_to_session_todos(dir, &steps);
    }
    Ok(ToolOutput::ok(serde_json::to_string(&payload)?)
        .with_metadata("key", json!(TASK_PLAN_BLACKBOARD_KEY))
        .with_metadata("version", json!(version)))
}

#[async_trait]
impl Tool for UpdatePlanTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "update_plan".to_owned(),
            description: "Publish or update the live current task, ordered next-step plan, and milestones shown in the user's Summary Panel.".to_owned(),
            parameters_schema: BTreeMap::from([
                ("type".to_owned(), json!("object")),
                (
                    "properties".to_owned(),
                    json!({
                        "current_task": { "type": "string", "description": "Short active task headline currently being executed." },
                        "steps": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "title": { "type": "string" },
                                    "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] },
                                    "detail": { "type": "string" }
                                },
                                "required": ["title"]
                            }
                        },
                        "milestones": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "title": { "type": "string" },
                                    "status": { "type": "string", "enum": ["planned", "active", "reached"] }
                                },
                                "required": ["title"]
                            }
                        }
                    }),
                ),
            ]),
            read_only: false,
            deferred: false,
            tags: vec!["plan".to_owned(), "summary".to_owned()],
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
        exec_update_plan_with_session(self.store.as_ref(), dir, &args, &ctx.agent_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::InMemoryBlackboardStore;

    #[tokio::test]
    async fn update_plan_writes_normalized_plan_to_blackboard() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("worker");
        let out = exec_update_plan(
            &store,
            &json!({
                "current_task": "Implement summary panel",
                "steps": [
                    { "title": "Build contract", "status": "done" },
                    { "title": "Wire UI", "status": "in_progress" },
                    { "title": "Run tests", "status": "pending" }
                ],
                "milestones": [
                    { "title": "Backend green", "status": "reached" },
                    { "title": "UI shipped", "status": "active" }
                ]
            }),
            &author,
        )
        .await
        .expect("update_plan");
        assert!(!out.is_error);
        let parsed: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(parsed["steps"][0]["status"], json!("completed"));
        assert_eq!(parsed["steps"][1]["status"], json!("in_progress"));
        assert_eq!(parsed["milestones"][0]["status"], json!("reached"));
        let entry = store.read(TASK_PLAN_BLACKBOARD_KEY).await.unwrap().unwrap();
        assert_eq!(entry.value["current_task"], json!("Implement summary panel"));
    }
}
