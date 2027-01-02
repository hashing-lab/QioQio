//! Domain-agnostic Main Thread tools for inspecting and controlling the `qioqiod`
//! thread-bound Mission Queue (`mission_enqueue`, `mission_status`, `mission_control`).
//!
//! Decoupled from `qioqio-daemon` via [`MissionControlClient`] so `qioqio-tools` maintains
//! zero dependency on daemon internals.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolRegistry, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Allowed actions for `mission_control`.
pub const VALID_MISSION_CONTROL_ACTIONS: [&str; 5] =
    ["pause", "resume", "steer", "extend_budget", "cancel"];

/// Parameters passed to [`MissionControlClient::enqueue`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionEnqueueParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub title: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scenario_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_slots: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_lock: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vantage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_token_budget: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_wall_budget_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_token_budget: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_wall_budget_secs: Option<u64>,
}

/// Parameters passed to [`MissionControlClient::status`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionStatusParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    #[serde(default)]
    pub include_events: bool,
}

/// Parameters passed to [`MissionControlClient::control`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionControlParams {
    pub mission_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<String>,
    pub action: String,
    #[serde(default)]
    pub release_lock: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_wall_secs: Option<u64>,
}

/// Decoupled client trait bridging Main Thread mission tools to `MissionQueueStore` / `qioqiod`.
#[async_trait]
pub trait MissionControlClient: Send + Sync {
    async fn enqueue(&self, req: MissionEnqueueParams) -> Result<Value, String>;
    async fn status(&self, req: MissionStatusParams) -> Result<Value, String>;
    async fn control(&self, req: MissionControlParams) -> Result<Value, String>;
}

tokio::task_local! {
    static APPROVED_MISSION_ESCALATION: bool;
}

/// 在已通过会话级 HITL 审批的作用域内执行只读模式下的 Mission 工具操作。
pub async fn with_approved_mission_escalation<F: std::future::Future>(fut: F) -> F::Output {
    APPROVED_MISSION_ESCALATION.scope(true, fut).await
}

pub fn is_mission_escalation_approved() -> bool {
    APPROVED_MISSION_ESCALATION
        .try_with(|v| *v)
        .unwrap_or(false)
}

/// Enqueues a new Mission (or appends a unit to an existing `mission_id`) on the Mission Queue.
pub struct MissionEnqueueTool {
    client: Arc<dyn MissionControlClient>,
}

impl MissionEnqueueTool {
    #[must_use]
    pub fn new(client: Arc<dyn MissionControlClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for MissionEnqueueTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "mission_id": { "type": "string", "description": "Optional existing mission_id to append this unit to." },
                "title": { "type": "string", "description": "Short mission or unit title." },
                "prompt": { "type": "string", "description": "Self-contained execution instructions for the unit." },
                "scenario_profile": { "type": "string", "description": "Scenario profile name (default: zero-day-audit)." },
                "max_slots": { "type": "integer", "description": "Maximum concurrent unit slots for a new mission (default: 2)." },
                "resource_lock": { "type": "string", "description": "Optional mutual-exclusion lock key (e.g. target://moduleA)." },
                "vantage": { "type": "string", "description": "Optional privilege/network vantage tag (e.g. unauth, auth_user, admin)." },
                "priority": { "type": "integer", "description": "Unit priority (higher runs first, default: 50)." },
                "unit_token_budget": { "type": "integer", "description": "Tier-1 per-unit token cap (0 = unlimited)." },
                "unit_wall_budget_secs": { "type": "integer", "description": "Tier-1 per-unit active wall-clock cap in seconds (0 = unlimited)." },
                "mission_token_budget": { "type": "integer", "description": "Tier-2 whole-mission token cap when creating a mission (0 = unlimited)." },
                "mission_wall_budget_secs": { "type": "integer", "description": "Tier-2 whole-mission wall-clock cap in seconds (0 = unlimited)." }
            }),
        );
        schema.insert("required".to_owned(), json!(["title", "prompt"]));
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "mission_enqueue",
            "Enqueues a thread-bound Mission or unit onto the durable SQLite WAL Mission Queue.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["mission".to_owned(), "async".to_owned()])
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(qioqio_core::CoreError::Cancelled);
        }
        if ctx.read_only && !is_mission_escalation_approved() {
            let title_preview = args
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("<mission>");
            return Ok(ToolOutput::err(format!(
                "mission_approval_required: mission_enqueue ('{title_preview}') requested in read-only/Plan mode"
            )));
        }
        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        if title.is_empty() {
            return Ok(ToolOutput::err("mission_enqueue requires non-empty 'title'"));
        }
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        if prompt.is_empty() {
            return Ok(ToolOutput::err("mission_enqueue requires non-empty 'prompt'"));
        }

        let req = MissionEnqueueParams {
            mission_id: args
                .get("mission_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            title,
            prompt,
            scenario_profile: args
                .get("scenario_profile")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            workdir: Some(ctx.workspace_root.display().to_string()),
            max_slots: args
                .get("max_slots")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok()),
            resource_lock: args
                .get("resource_lock")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            vantage: args
                .get("vantage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            priority: args
                .get("priority")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok()),
            unit_token_budget: args.get("unit_token_budget").and_then(Value::as_u64),
            unit_wall_budget_secs: args.get("unit_wall_budget_secs").and_then(Value::as_u64),
            mission_token_budget: args.get("mission_token_budget").and_then(Value::as_u64),
            mission_wall_budget_secs: args.get("mission_wall_budget_secs").and_then(Value::as_u64),
        };

        match self.client.enqueue(req).await {
            Ok(val) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
            )),
            Err(err) => Ok(ToolOutput::err(format!("mission_enqueue failed: {err}"))),
        }
    }
}

/// Read-only status query tool for the Mission Queue.
pub struct MissionStatusTool {
    client: Arc<dyn MissionControlClient>,
}

impl MissionStatusTool {
    #[must_use]
    pub fn new(client: Arc<dyn MissionControlClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for MissionStatusTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "mission_id": { "type": "string", "description": "Optional mission_id; omit for active mission summary." },
                "include_events": { "type": "boolean", "description": "Include recent mission_events audit records." }
            }),
        );
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "mission_status",
            "Inspects Mission Queue status, unit slots, resource locks, budgets, and cloud tasks.",
            schema,
        )
        .with_read_only(true)
        .with_tags(vec!["mission".to_owned(), "read_only".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let req = MissionStatusParams {
            mission_id: args
                .get("mission_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            include_events: args
                .get("include_events")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        match self.client.status(req).await {
            Ok(val) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
            )),
            Err(err) => Ok(ToolOutput::err(format!("mission_status failed: {err}"))),
        }
    }
}

/// Operator/Main-Thread control tool for pausing, resuming, steering, extending budgets, or cancelling missions/units.
pub struct MissionControlTool {
    client: Arc<dyn MissionControlClient>,
}

impl MissionControlTool {
    #[must_use]
    pub fn new(client: Arc<dyn MissionControlClient>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Tool for MissionControlTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "mission_id": { "type": "string", "description": "Target mission_id." },
                "unit_id": { "type": "string", "description": "Optional target unit_id." },
                "action": {
                    "type": "string",
                    "enum": ["pause", "resume", "steer", "extend_budget", "cancel"],
                    "description": "Control operation to execute."
                },
                "release_lock": { "type": "boolean", "description": "When pausing, release SessionWriteLock and resource_lock for cold suspend." },
                "message": { "type": "string", "description": "Steering directive for action='steer'." },
                "additional_tokens": { "type": "integer", "description": "Additional mission token budget for action='extend_budget'." },
                "additional_wall_secs": { "type": "integer", "description": "Additional mission wall-clock budget in seconds for action='extend_budget'." }
            }),
        );
        schema.insert("required".to_owned(), json!(["mission_id", "action"]));
        schema.insert("additionalProperties".to_owned(), json!(false));

        ToolSpec::new(
            "mission_control",
            "Controls a running Mission or unit: pause (hot or release_lock cold), resume, steer, extend_budget, or cancel.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["mission".to_owned(), "control".to_owned()])
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(qioqio_core::CoreError::Cancelled);
        }
        if ctx.read_only && !is_mission_escalation_approved() {
            let act_preview = args
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("<action>");
            return Ok(ToolOutput::err(format!(
                "mission_approval_required: mission_control ('{act_preview}') requested in read-only/Plan mode"
            )));
        }
        let mission_id = args
            .get("mission_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        if mission_id.is_empty() {
            return Ok(ToolOutput::err("mission_control requires non-empty 'mission_id'"));
        }
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !VALID_MISSION_CONTROL_ACTIONS.contains(&action.as_str()) {
            return Ok(ToolOutput::err(format!(
                "invalid mission_control action '{action}' (expected one of: {})",
                VALID_MISSION_CONTROL_ACTIONS.join(", ")
            )));
        }

        let message = args
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if action == "steer" && message.is_none() {
            return Ok(ToolOutput::err(
                "mission_control action='steer' requires non-empty 'message'",
            ));
        }

        let req = MissionControlParams {
            mission_id,
            unit_id: args
                .get("unit_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            action,
            release_lock: args
                .get("release_lock")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            message,
            additional_tokens: args.get("additional_tokens").and_then(Value::as_u64),
            additional_wall_secs: args.get("additional_wall_secs").and_then(Value::as_u64),
        };

        match self.client.control(req).await {
            Ok(val) => Ok(ToolOutput::ok(
                serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
            )),
            Err(err) => Ok(ToolOutput::err(format!("mission_control failed: {err}"))),
        }
    }
}

/// Registers the 3 flat-schema Main Thread Mission Queue tools (`mission_enqueue`,
/// `mission_status`, `mission_control`) onto `registry`.
pub fn register_mission_tools(
    registry: &mut ToolRegistry,
    client: Arc<dyn MissionControlClient>,
) -> CoreResult<()> {
    registry.register_builtin(Arc::new(MissionEnqueueTool::new(Arc::clone(&client))))?;
    registry.register_builtin(Arc::new(MissionStatusTool::new(Arc::clone(&client))))?;
    registry.register_builtin(Arc::new(MissionControlTool::new(client)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, SessionId, canonical_json_string};
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockMissionClient {
        enqueued: Mutex<Vec<MissionEnqueueParams>>,
        controlled: Mutex<Vec<MissionControlParams>>,
    }

    #[async_trait]
    impl MissionControlClient for MockMissionClient {
        async fn enqueue(&self, req: MissionEnqueueParams) -> Result<Value, String> {
            self.enqueued.lock().unwrap().push(req.clone());
            Ok(json!({ "mission_id": "m-1", "title": req.title }))
        }

        async fn status(&self, req: MissionStatusParams) -> Result<Value, String> {
            Ok(json!({
                "mission_id": req.mission_id.unwrap_or_else(|| "m-1".to_owned()),
                "include_events": req.include_events,
                "status": "running"
            }))
        }

        async fn control(&self, req: MissionControlParams) -> Result<Value, String> {
            self.controlled.lock().unwrap().push(req.clone());
            Ok(json!({
                "mission_id": req.mission_id,
                "action": req.action,
                "release_lock": req.release_lock
            }))
        }
    }

    #[tokio::test]
    async fn mission_tools_register_flat_schemas_and_dispatch_cleanly() {
        let client = Arc::new(MockMissionClient::default());
        let mut reg = ToolRegistry::new();
        register_mission_tools(&mut reg, client.clone()).unwrap();

        for (name, ro, safe) in [
            ("mission_enqueue", false, false),
            ("mission_status", true, true),
            ("mission_control", false, false),
        ] {
            let entry = reg.get_registered(name).expect(name);
            assert_eq!(entry.spec.read_only, ro);
            assert_eq!(entry.tool.is_concurrency_safe(), safe);
            let schema_val = Value::Object(
                entry
                    .spec
                    .parameters_schema
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            );
            assert_eq!(
                entry.spec.canonical_schema_json(),
                canonical_json_string(&schema_val)
            );
        }

        let ctx = ToolContext::new(
            SessionId::new(),
            AgentId::from_string("main"),
            std::path::PathBuf::from("/tmp/ws"),
        );

        let enq = reg.get_registered("mission_enqueue").unwrap().tool.clone();
        let out = enq
            .execute(
                json!({
                    "title": "Audit parser",
                    "prompt": "Check parser boundaries",
                    "resource_lock": "target://parser",
                    "vantage": "unauth"
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(client.enqueued.lock().unwrap().len(), 1);

        let ctrl = reg.get_registered("mission_control").unwrap().tool.clone();
        let bad = ctrl
            .execute(json!({ "mission_id": "m-1", "action": "bogus" }), &ctx)
            .await
            .unwrap();
        assert!(bad.is_error);

        let missing_msg = ctrl
            .execute(json!({ "mission_id": "m-1", "action": "steer" }), &ctx)
            .await
            .unwrap();
        assert!(missing_msg.is_error);

        let ok_pause = ctrl
            .execute(
                json!({ "mission_id": "m-1", "action": "pause", "release_lock": true }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!ok_pause.is_error);
        assert_eq!(client.controlled.lock().unwrap().len(), 1);
        assert!(client.controlled.lock().unwrap()[0].release_lock);
    }
}
