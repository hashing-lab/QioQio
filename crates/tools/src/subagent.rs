use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolsResult};
use crate::fs_tools::build_object_schema;

pub const DEFAULT_SUBAGENT_MAX_STEPS: u32 = 12;
pub const MAX_SUBAGENT_MAX_STEPS: u32 = 12;
pub const MAX_CONFIGURABLE_SUBAGENT_STEPS: u32 = 500;
pub const DEFAULT_SUBAGENT_TOKEN_BUDGET_PCT: u8 = 25;
pub const MAX_SUBAGENT_TOKEN_BUDGET_PCT: u8 = 25;
pub const MAX_CONFIGURABLE_SUBAGENT_TOKEN_BUDGET_PCT: u8 = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStrategy {
    #[default]
    StaticSearch,
    CompileExec,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRequest {
    pub task: String,
    pub executor: String,
    pub strategy: SubagentStrategy,
    pub max_steps: Option<u32>,
    pub token_budget_pct: Option<u8>,
    pub target_files: Vec<String>,
    pub roster_role: Option<String>,
    pub context_notes: Option<String>,
    /// Optional working directory override for the isolated subagent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
    /// Optional wall-clock limit in seconds (clamped by delegate policy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_secs: Option<u64>,
    /// Optional process environment overrides passed into the subagent's execution context.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentOutcome {
    pub summary: String,
    pub evidence_event_ids: Vec<String>,
    pub file_line_refs: Vec<String>,
    pub used_steps: u32,
    pub used_tokens: u64,
    pub serialized_due_to_429: bool,
    pub aborted: bool,
}

#[async_trait]
pub trait SubagentDelegate: Send + Sync {
    async fn spawn(&self, ctx: &ToolContext, req: SubagentRequest) -> CoreResult<SubagentOutcome>;

    async fn spawn_background(
        &self,
        _ctx: &ToolContext,
        _req: SubagentRequest,
    ) -> CoreResult<String> {
        Err(qioqio_core::CoreError::tool(
            "spawn_subagent",
            "background subagent execution is not supported by this delegate",
        ))
    }
}

#[derive(Debug, Deserialize)]
struct SpawnSubagentArgs {
    #[serde(default)]
    background: bool,
    task: String,
    #[serde(default = "default_executor")]
    executor: String,
    #[serde(default)]
    strategy: SubagentStrategy,
    #[serde(default)]
    max_steps: Option<u32>,
    #[serde(default)]
    token_budget_pct: Option<u8>,
    #[serde(default)]
    target_files: Vec<String>,
    #[serde(default)]
    roster_role: Option<String>,
    #[serde(default)]
    context_notes: Option<String>,
    #[serde(default)]
    work_dir: Option<String>,
    #[serde(default)]
    max_wall_secs: Option<u64>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn default_executor() -> String {
    "native".to_owned()
}

pub fn validate_subagent_executor(executor: &str) -> ToolsResult<()> {
    let trimmed = executor.trim();
    if trimmed == "native" {
        return Ok(());
    }
    if let Some(rest) = trimmed.strip_prefix("acp:")
        && !rest.trim().is_empty()
    {
        return Ok(());
    }
    if let Some(rest) = trimmed.strip_prefix("cli:")
        && !rest.trim().is_empty()
    {
        return Ok(());
    }
    Err(ToolError::InvalidInput {
        tool: "spawn_subagent".to_owned(),
        message: format!(
            "invalid executor '{executor}': expected 'native', 'acp:<name>', or 'cli:<name>'"
        ),
    })
}

fn validate_target_files(files: &[String]) -> ToolsResult<Vec<String>> {
    let mut out = Vec::with_capacity(files.len());
    for raw in files {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(ToolError::InvalidInput {
                tool: "spawn_subagent".to_owned(),
                message: "target_files entries must be non-empty and free of NUL bytes".to_owned(),
            });
        }
        if Path::new(trimmed)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(ToolError::PathTraversal {
                tool: "spawn_subagent".to_owned(),
                path: trimmed.into(),
                reason: "target_files entries must not contain '..'".to_owned(),
            });
        }
        out.push(trimmed.to_owned());
    }
    Ok(out)
}

fn validate_work_dir(raw: Option<String>) -> ToolsResult<Option<String>> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.contains('\0') {
        return Err(ToolError::InvalidInput {
            tool: "spawn_subagent".to_owned(),
            message: "work_dir must not contain NUL bytes".to_owned(),
        });
    }
    let path = Path::new(trimmed);
    if !path.is_absolute()
        && path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ToolError::PathTraversal {
            tool: "spawn_subagent".to_owned(),
            path: trimmed.into(),
            reason: "relative work_dir must not contain '..'".to_owned(),
        });
    }
    Ok(Some(trimmed.to_owned()))
}

fn validate_subagent_env(env: BTreeMap<String, String>) -> ToolsResult<BTreeMap<String, String>> {
    const FORBIDDEN_KEYS: &[&str] = &[
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
    ];
    let mut out = BTreeMap::new();
    for (k, v) in env {
        let key = k.trim();
        if key.is_empty() || key.contains('=') || key.contains('\0') || v.contains('\0') {
            return Err(ToolError::InvalidInput {
                tool: "spawn_subagent".to_owned(),
                message: format!("invalid env entry '{k}'"),
            });
        }
        if FORBIDDEN_KEYS
            .iter()
            .any(|blocked| blocked.eq_ignore_ascii_case(key))
        {
            return Err(ToolError::InvalidInput {
                tool: "spawn_subagent".to_owned(),
                message: format!("env key '{key}' is not permitted"),
            });
        }
        out.insert(key.to_owned(), v);
    }
    Ok(out)
}

#[derive(Clone)]
pub struct SpawnSubagentTool {
    delegate: Arc<dyn SubagentDelegate>,
    max_steps_cap: u32,
    max_token_budget_pct: u8,
    max_wall_secs_cap: Option<u64>,
}

impl SpawnSubagentTool {
    pub fn new(delegate: Arc<dyn SubagentDelegate>) -> Self {
        Self {
            delegate,
            max_steps_cap: DEFAULT_SUBAGENT_MAX_STEPS,
            max_token_budget_pct: MAX_SUBAGENT_TOKEN_BUDGET_PCT,
            max_wall_secs_cap: None,
        }
    }

    pub fn with_caps(mut self, max_steps_cap: u32, max_token_budget_pct: u8) -> Self {
        self.max_steps_cap = max_steps_cap.clamp(1, MAX_CONFIGURABLE_SUBAGENT_STEPS);
        self.max_token_budget_pct =
            max_token_budget_pct.clamp(1, MAX_CONFIGURABLE_SUBAGENT_TOKEN_BUDGET_PCT);
        self
    }

    pub fn with_max_wall_secs_cap(mut self, max_wall_secs: u64) -> Self {
        self.max_wall_secs_cap = Some(max_wall_secs.max(1));
        self
    }

    pub fn delegate(&self) -> &Arc<dyn SubagentDelegate> {
        &self.delegate
    }
}

#[async_trait]
impl Tool for SpawnSubagentTool {
    fn spec(&self) -> ToolSpec {
        let schema = build_object_schema(
            vec![
                (
                    "background",
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "When true, launch the subagent asynchronously and return its subagent_id immediately so the leader can keep reasoning, receive messages, steer mid-flight, or wait later."
                    }),
                ),
                (
                    "context_notes",
                    json!({
                        "type": "string",
                        "description": "Optional scoped context hints passed to the isolated subagent."
                    }),
                ),
                (
                    "env",
                    json!({
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Optional non-secret environment variable overrides passed into the subagent context."
                    }),
                ),
                (
                    "executor",
                    json!({
                        "type": "string",
                        "default": "native",
                        "description": "Execution target: 'native', 'acp:<adapter>', or 'cli:<adapter>'."
                    }),
                ),
                (
                    "max_steps",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": self.max_steps_cap,
                        "default": self.max_steps_cap,
                        "description": format!("Maximum reasoning/tool steps (capped at {}).", self.max_steps_cap)
                    }),
                ),
                (
                    "max_wall_secs",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional wall-clock timeout in seconds for this subagent (clamped to orchestrator ceiling)."
                    }),
                ),
                (
                    "roster_role",
                    json!({
                        "type": "string",
                        "description": "Optional squad role name (e.g. 'hunter', 'builder', 'devils_advocate')."
                    }),
                ),
                (
                    "strategy",
                    json!({
                        "type": "string",
                        "enum": ["static_search", "compile_exec"],
                        "default": "static_search",
                        "description": "Orthogonal subagent strategy (static_search or compile_exec)."
                    }),
                ),
                (
                    "target_files",
                    json!({
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Workspace-relative file paths the subagent should focus on."
                    }),
                ),
                (
                    "task",
                    json!({
                        "type": "string",
                        "description": "Focused subtask prompt for the context-isolated subagent."
                    }),
                ),
                (
                    "token_budget_pct",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "maximum": self.max_token_budget_pct,
                        "default": self.max_token_budget_pct,
                        "description": format!("Percentage slice of remaining token budget (1..={}).", self.max_token_budget_pct)
                    }),
                ),
                (
                    "work_dir",
                    json!({
                        "type": "string",
                        "description": "Optional isolated working directory path for the subagent."
                    }),
                ),
            ],
            &["task"],
        );

        ToolSpec::new(
            "spawn_subagent",
            "Spawn a context-isolated subagent with strict step/token slices and orthogonal strategy.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["subagent".to_owned(), "delegate".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled.into());
        }

        let parsed: SpawnSubagentArgs =
            serde_json::from_value(args).map_err(|e| ToolError::InvalidInput {
                tool: "spawn_subagent".to_owned(),
                message: e.to_string(),
            })?;

        if parsed.task.trim().is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "spawn_subagent".to_owned(),
                message: "task must not be empty".to_owned(),
            }
            .into());
        }

        let executor = parsed.executor.trim().to_owned();
        validate_subagent_executor(&executor)?;

        if ctx.read_only && parsed.strategy == SubagentStrategy::CompileExec {
            return Err(ToolError::ContextReadOnlyViolation {
                tool: "spawn_subagent".to_owned(),
                action: "compile_exec subagent".to_owned(),
            }
            .into());
        }

        let max_steps = match parsed.max_steps {
            None => self.max_steps_cap,
            Some(0) => {
                return Err(ToolError::InvalidInput {
                    tool: "spawn_subagent".to_owned(),
                    message: "max_steps must be >= 1".to_owned(),
                }
                .into());
            }
            Some(n) => n.min(self.max_steps_cap),
        };

        let token_budget_pct = match parsed.token_budget_pct {
            None => self.max_token_budget_pct,
            Some(0) => {
                return Err(ToolError::InvalidInput {
                    tool: "spawn_subagent".to_owned(),
                    message: "token_budget_pct must be between 1 and 25".to_owned(),
                }
                .into());
            }
            Some(pct) if pct > self.max_token_budget_pct => {
                return Err(ToolError::InvalidInput {
                    tool: "spawn_subagent".to_owned(),
                    message: format!(
                        "token_budget_pct {pct} exceeds cap {}",
                        self.max_token_budget_pct
                    ),
                }
                .into());
            }
            Some(pct) => pct,
        };

        let target_files = validate_target_files(&parsed.target_files)?;
        let work_dir = validate_work_dir(parsed.work_dir)?;
        let env = validate_subagent_env(parsed.env)?;
        let max_wall_secs = match parsed.max_wall_secs {
            None => None,
            Some(0) => {
                return Err(ToolError::InvalidInput {
                    tool: "spawn_subagent".to_owned(),
                    message: "max_wall_secs must be >= 1".to_owned(),
                }
                .into());
            }
            Some(secs) => Some(match self.max_wall_secs_cap {
                Some(cap) => secs.min(cap),
                None => secs,
            }),
        };
        let req = SubagentRequest {
            task: parsed.task.trim().to_owned(),
            executor: executor.clone(),
            strategy: parsed.strategy,
            max_steps: Some(max_steps),
            token_budget_pct: Some(token_budget_pct),
            target_files,
            roster_role: parsed.roster_role.and_then(|s| {
                let t = s.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_owned())
                }
            }),
            context_notes: parsed.context_notes.and_then(|s| {
                let t = s.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_owned())
                }
            }),
            work_dir,
            max_wall_secs,
            env,
        };

        if parsed.background {
            let subagent_id = self.delegate.spawn_background(ctx, req.clone()).await?;
            let payload = json!({
                "subagent_id": subagent_id,
                "status": "running",
                "background": true,
                "executor": executor,
                "strategy": parsed.strategy,
                "roster_role": req.roster_role,
            });
            return Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
                .with_metadata("subagent_id", json!(subagent_id))
                .with_metadata("background", json!(true))
                .with_metadata("status", json!("running"))
                .with_metadata("executor", json!(executor))
                .with_metadata("strategy", json!(parsed.strategy))
                .with_metadata("max_steps", json!(max_steps))
                .with_metadata("token_budget_pct", json!(token_budget_pct)));
        }

        let outcome = self.delegate.spawn(ctx, req).await?;
        let rendered = serde_json::to_string_pretty(&outcome)?;

        Ok(ToolOutput::ok(rendered)
            .with_metadata("executor", json!(executor))
            .with_metadata("strategy", json!(parsed.strategy))
            .with_metadata("max_steps", json!(max_steps))
            .with_metadata("token_budget_pct", json!(token_budget_pct))
            .with_metadata("used_steps", json!(outcome.used_steps))
            .with_metadata("used_tokens", json!(outcome.used_tokens))
            .with_metadata("evidence_event_ids", json!(outcome.evidence_event_ids))
            .with_metadata("file_line_refs", json!(outcome.file_line_refs))
            .with_metadata("serialized_due_to_429", json!(outcome.serialized_due_to_429))
            .with_metadata("aborted", json!(outcome.aborted)))
    }
}
