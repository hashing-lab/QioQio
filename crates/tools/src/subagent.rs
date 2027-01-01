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

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Ord, PartialOrd, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    Fast,
    #[default]
    Default,
    Frontier,
}

impl ModelTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Default => "default",
            Self::Frontier => "frontier",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStrategy {
    #[default]
    StaticSearch,
    CompileExec,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentIsolation {
    #[default]
    Shared,
    Worktree,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRequest {
    pub task: String,
    pub executor: String,
    pub strategy: SubagentStrategy,
    pub max_steps: Option<u32>,
    /// Optional explicit token budget for this subagent (independent of parent pool when parent is unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    pub token_budget_pct: Option<u8>,
    /// Optional per-subagent auto-compaction trigger ceiling in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_max_tokens: Option<u64>,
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
    /// Optional named model tier (`fast`, `default`, `frontier`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_tier: Option<ModelTier>,
    /// Optional prior `subagent_id` to resume from its persisted event lineage (opt-in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_subagent_id: Option<String>,
    /// Optional hypothesis branch group identifier (opt-in; max 3 active branches per group).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_group_id: Option<String>,
    /// When true, completing successfully cancels all running siblings in `branch_group_id`.
    #[serde(default)]
    pub cancel_siblings_on_success: bool,
    /// Task-scoped workspace isolation mode (`shared` default, `worktree` for heavy parallel tasks).
    #[serde(default)]
    pub isolation: SubagentIsolation,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_model_tier: Option<ModelTier>,
    #[serde(default)]
    pub frontier_slot_busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_group_id: Option<String>,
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
    strategy: Option<SubagentStrategy>,
    #[serde(default)]
    max_steps: Option<u32>,
    #[serde(default)]
    max_tokens: Option<u64>,
    #[serde(default)]
    token_budget_pct: Option<u8>,
    #[serde(default)]
    compaction_max_tokens: Option<u64>,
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
    #[serde(default)]
    model_tier: Option<ModelTier>,
    #[serde(default)]
    resume_subagent_id: Option<String>,
    #[serde(default)]
    branch_group_id: Option<String>,
    #[serde(default)]
    cancel_siblings_on_success: bool,
    #[serde(default)]
    isolation: SubagentIsolation,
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
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ToolError::PathTraversal {
            tool: "spawn_subagent".to_owned(),
            path: trimmed.into(),
            reason: "work_dir must not contain '..'".to_owned(),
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
            || key.to_ascii_uppercase().starts_with("QIOQIO_")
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

fn validate_resume_subagent_id(raw: Option<String>) -> ToolsResult<Option<String>> {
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
            message: "resume_subagent_id must not contain NUL bytes".to_owned(),
        });
    }
    if trimmed.contains("..") || trimmed.contains('/') || trimmed.contains('\\') {
        return Err(ToolError::PathTraversal {
            tool: "spawn_subagent".to_owned(),
            path: trimmed.into(),
            reason: "resume_subagent_id must not contain path separators or '..'".to_owned(),
        });
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ToolError::InvalidInput {
            tool: "spawn_subagent".to_owned(),
            message: "resume_subagent_id must match [A-Za-z0-9_-]+".to_owned(),
        });
    }
    Ok(Some(trimmed.to_owned()))
}

fn validate_branch_group_id(raw: Option<String>) -> ToolsResult<Option<String>> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 128 {
        return Err(ToolError::InvalidInput {
            tool: "spawn_subagent".to_owned(),
            message: "branch_group_id must be at most 128 characters".to_owned(),
        });
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
    {
        return Err(ToolError::InvalidInput {
            tool: "spawn_subagent".to_owned(),
            message: "branch_group_id must contain only ASCII [A-Za-z0-9._:-]".to_owned(),
        });
    }
    Ok(Some(trimmed.to_owned()))
}

#[derive(Clone)]
pub struct SpawnSubagentTool {
    delegate: Arc<dyn SubagentDelegate>,
    max_steps_cap: u32,
    max_token_budget_pct: u8,
    max_wall_secs_cap: Option<u64>,
    default_strategy: SubagentStrategy,
    expose_room_isolation: bool,
    expose_budget_controls: bool,
}

impl SpawnSubagentTool {
    pub fn new(delegate: Arc<dyn SubagentDelegate>) -> Self {
        Self {
            delegate,
            max_steps_cap: DEFAULT_SUBAGENT_MAX_STEPS,
            max_token_budget_pct: MAX_SUBAGENT_TOKEN_BUDGET_PCT,
            max_wall_secs_cap: None,
            default_strategy: SubagentStrategy::StaticSearch,
            expose_room_isolation: false,
            expose_budget_controls: false,
        }
    }

    pub fn with_default_strategy(mut self, strategy: SubagentStrategy) -> Self {
        self.default_strategy = strategy;
        self
    }

    /// Configures step and token-percentage caps. `max_steps_cap == 0` means no default step
    /// cap (unlimited unless the caller explicitly specifies `max_steps`).
    pub fn with_caps(mut self, max_steps_cap: u32, max_token_budget_pct: u8) -> Self {
        self.max_steps_cap = if max_steps_cap == 0 {
            0
        } else {
            max_steps_cap.clamp(1, MAX_CONFIGURABLE_SUBAGENT_STEPS)
        };
        self.max_token_budget_pct =
            max_token_budget_pct.clamp(1, MAX_CONFIGURABLE_SUBAGENT_TOKEN_BUDGET_PCT);
        self
    }

    /// Configures wall-clock timeout ceiling. `max_wall_secs == 0` removes the default ceiling.
    pub fn with_max_wall_secs_cap(mut self, max_wall_secs: u64) -> Self {
        self.max_wall_secs_cap = (max_wall_secs > 0).then_some(max_wall_secs);
        self
    }

    /// Opt-in flag used inside Multi-Agent Rooms so single-agent golden ToolSpec hashes stay unchanged.
    pub fn with_room_isolation(mut self, expose: bool) -> Self {
        self.expose_room_isolation = expose;
        self
    }

    /// Opt-in flag to expose explicit `max_tokens` and `compaction_max_tokens` controls in the
    /// ToolSpec schema without altering golden ToolSpec hashes for legacy benchmark profiles.
    pub fn with_budget_controls(mut self, expose: bool) -> Self {
        self.expose_budget_controls = expose;
        self
    }

    pub fn delegate(&self) -> &Arc<dyn SubagentDelegate> {
        &self.delegate
    }
}

#[async_trait]
impl Tool for SpawnSubagentTool {
    fn spec(&self) -> ToolSpec {
        let expose_budget = self.expose_budget_controls || self.max_steps_cap == 0;
        let max_steps_schema = if self.max_steps_cap == 0 {
            json!({
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_CONFIGURABLE_SUBAGENT_STEPS,
                "description": "Optional maximum reasoning/tool steps. Omit for unlimited (relying on auto-compaction); set only when the user explicitly requests a step cap."
            })
        } else {
            json!({
                "type": "integer",
                "minimum": 1,
                "maximum": self.max_steps_cap,
                "default": self.max_steps_cap,
                "description": format!("Maximum reasoning/tool steps (capped at {}).", self.max_steps_cap)
            })
        };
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
                    "branch_group_id",
                    json!({
                        "type": "string",
                        "description": "Optional hypothesis branch group identifier (opt-in; enforces <= 3 active branches per group)."
                    }),
                ),
                (
                    "cancel_siblings_on_success",
                    json!({
                        "type": "boolean",
                        "default": false,
                        "description": "When true and branch_group_id is set, successful completion automatically cancels remaining running siblings in the same branch group."
                    }),
                ),
            ]
            .into_iter()
            .chain(expose_budget.then(|| {
                (
                    "compaction_max_tokens",
                    json!({
                        "type": "integer",
                        "minimum": 4096,
                        "description": "Optional auto-compaction trigger ceiling in tokens for this subagent (overrides scenario default; useful for keeping long-chain subagents sharp)."
                    }),
                )
            }))
            .chain([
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
            ])
            .chain(self.expose_room_isolation.then(|| {
                (
                    "isolation",
                    json!({
                        "type": "string",
                        "enum": ["shared", "worktree"],
                        "default": "shared",
                        "description": "Task-scoped workspace isolation: 'shared' edits directly in the session workspace; 'worktree' allocates an isolated git worktree for large/parallel tasks."
                    }),
                )
            }))
            .chain([(
                "max_steps",
                max_steps_schema,
            )])
            .chain(expose_budget.then(|| {
                (
                    "max_tokens",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional explicit cumulative token budget for this subagent. Omit for unlimited in interactive sessions; set only when the user explicitly requests a token cap."
                    }),
                )
            }))
            .chain([
                (
                    "max_wall_secs",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional wall-clock timeout in seconds for this subagent (clamped to orchestrator ceiling)."
                    }),
                ),
                (
                    "model_tier",
                    json!({
                        "type": "string",
                        "enum": ["fast", "default", "frontier"],
                        "description": "Optional named model tier ('fast', 'default', or 'frontier'). Omitted defaults to 'default'; unconfigured tiers fall back silently to 'default'."
                    }),
                ),
                (
                    "resume_subagent_id",
                    json!({
                        "type": "string",
                        "description": "Optional prior subagent_id to resume from its persisted event log and work_dir (opt-in)."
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
                        "default": match self.default_strategy {
                            SubagentStrategy::StaticSearch => "static_search",
                            SubagentStrategy::CompileExec => "compile_exec",
                        },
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
            ])
            .collect(),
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

        let effective_strategy = parsed.strategy.unwrap_or(self.default_strategy);
        if ctx.read_only && effective_strategy == SubagentStrategy::CompileExec {
            return Err(ToolError::ContextReadOnlyViolation {
                tool: "spawn_subagent".to_owned(),
                action: "compile_exec subagent".to_owned(),
            }
            .into());
        }

        let max_steps = match parsed.max_steps {
            None => (self.max_steps_cap > 0).then_some(self.max_steps_cap),
            Some(0) => {
                return Err(ToolError::InvalidInput {
                    tool: "spawn_subagent".to_owned(),
                    message: "max_steps must be >= 1".to_owned(),
                }
                .into());
            }
            Some(n) => Some(if self.max_steps_cap == 0 {
                n.min(MAX_CONFIGURABLE_SUBAGENT_STEPS)
            } else {
                n.min(self.max_steps_cap)
            }),
        };

        let max_tokens = match parsed.max_tokens {
            None => None,
            Some(0) => {
                return Err(ToolError::InvalidInput {
                    tool: "spawn_subagent".to_owned(),
                    message: "max_tokens must be >= 1".to_owned(),
                }
                .into());
            }
            Some(n) => Some(n),
        };

        let compaction_max_tokens = match parsed.compaction_max_tokens {
            None => None,
            Some(v) if v < 4_096 => {
                return Err(ToolError::InvalidInput {
                    tool: "spawn_subagent".to_owned(),
                    message: "compaction_max_tokens must be >= 4096".to_owned(),
                }
                .into());
            }
            Some(v) => Some(v),
        };

        let token_budget_pct = match parsed.token_budget_pct {
            None => self.max_token_budget_pct,
            Some(0) => {
                return Err(ToolError::InvalidInput {
                    tool: "spawn_subagent".to_owned(),
                    message: format!(
                        "token_budget_pct must be between 1 and {}",
                        self.max_token_budget_pct
                    ),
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
        let resume_subagent_id = validate_resume_subagent_id(parsed.resume_subagent_id)?;
        let branch_group_id = validate_branch_group_id(parsed.branch_group_id)?;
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
            strategy: effective_strategy,
            max_steps,
            max_tokens,
            token_budget_pct: Some(token_budget_pct),
            compaction_max_tokens,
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
            model_tier: parsed.model_tier,
            resume_subagent_id,
            branch_group_id,
            cancel_siblings_on_success: parsed.cancel_siblings_on_success,
            isolation: parsed.isolation,
        };

        if parsed.background {
            let requested_tier = req.model_tier.unwrap_or_default();
            let subagent_id = self.delegate.spawn_background(ctx, req.clone()).await?;
            let payload = json!({
                "subagent_id": subagent_id,
                "status": "running",
                "background": true,
                "executor": executor,
                "strategy": effective_strategy,
                "roster_role": req.roster_role,
                "model_tier": requested_tier,
                "branch_group_id": req.branch_group_id,
            });
            let mut out = ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
                .with_metadata("subagent_id", json!(subagent_id))
                .with_metadata("effective_model_tier", json!(requested_tier))
                .with_metadata("background", json!(true))
                .with_metadata("status", json!("running"))
                .with_metadata("executor", json!(executor))
                .with_metadata("strategy", json!(effective_strategy))
                .with_metadata("max_steps", json!(max_steps))
                .with_metadata("token_budget_pct", json!(token_budget_pct));
            if let Some(gid) = &req.branch_group_id {
                out = out.with_metadata("branch_group_id", json!(gid));
            }
            return Ok(out);
        }

        let requested_tier = req.model_tier.unwrap_or_default();
        let outcome = match self.delegate.spawn(ctx, req).await {
            Ok(outcome) => outcome,
            Err(qioqio_core::CoreError::BudgetExceeded(reason)) => {
                // Child budget exhaustion MUST NOT propagate as a fatal parent `BudgetExceeded`
                // through `ToolScheduler`; return a structured tool error so sibling subagent
                // results and the parent orchestrator session remain intact.
                let payload = json!({
                    "status": "budget_exceeded",
                    "aborted": true,
                    "error": reason,
                    "executor": executor,
                    "strategy": effective_strategy,
                    "max_steps": max_steps,
                    "token_budget_pct": token_budget_pct,
                    "note": "Subagent exceeded its own execution budget; parent session and sibling subagent results remain intact."
                });
                return Ok(ToolOutput::err(serde_json::to_string_pretty(&payload)?)
                    .with_metadata("status", json!("budget_exceeded"))
                    .with_metadata("aborted", json!(true))
                    .with_metadata("executor", json!(executor))
                    .with_metadata("strategy", json!(effective_strategy))
                    .with_metadata("max_steps", json!(max_steps))
                    .with_metadata("token_budget_pct", json!(token_budget_pct)));
            }
            Err(qioqio_core::CoreError::Cancelled) if !ctx.is_cancelled() => {
                let payload = json!({
                    "status": "cancelled",
                    "aborted": true,
                    "error": "subagent cancelled",
                    "executor": executor,
                    "strategy": effective_strategy,
                });
                return Ok(ToolOutput::err(serde_json::to_string_pretty(&payload)?)
                    .with_metadata("status", json!("cancelled"))
                    .with_metadata("aborted", json!(true))
                    .with_metadata("executor", json!(executor))
                    .with_metadata("strategy", json!(effective_strategy)));
            }
            Err(err) => return Err(err),
        };
        let rendered = serde_json::to_string_pretty(&outcome)?;
        let effective_tier = outcome.effective_model_tier.unwrap_or(requested_tier);

        let mut out = ToolOutput::ok(rendered)
            .with_metadata("executor", json!(executor))
            .with_metadata("strategy", json!(effective_strategy))
            .with_metadata("max_steps", json!(max_steps))
            .with_metadata("token_budget_pct", json!(token_budget_pct))
            .with_metadata("effective_model_tier", json!(effective_tier))
            .with_metadata("frontier_slot_busy", json!(outcome.frontier_slot_busy))
            .with_metadata("used_steps", json!(outcome.used_steps))
            .with_metadata("used_tokens", json!(outcome.used_tokens))
            .with_metadata("evidence_event_ids", json!(outcome.evidence_event_ids))
            .with_metadata("file_line_refs", json!(outcome.file_line_refs))
            .with_metadata("serialized_due_to_429", json!(outcome.serialized_due_to_429))
            .with_metadata("aborted", json!(outcome.aborted));
        if let Some(id) = &outcome.subagent_id {
            out = out.with_metadata("subagent_id", json!(id));
        }
        if let Some(gid) = &outcome.branch_group_id {
            out = out.with_metadata("branch_group_id", json!(gid));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, SessionId};

    struct TierMockDelegate;

    #[async_trait]
    impl SubagentDelegate for TierMockDelegate {
        async fn spawn(&self, _ctx: &ToolContext, req: SubagentRequest) -> CoreResult<SubagentOutcome> {
            Ok(SubagentOutcome {
                summary: "ok".to_owned(),
                evidence_event_ids: Vec::new(),
                file_line_refs: Vec::new(),
                used_steps: 1,
                used_tokens: 10,
                serialized_due_to_429: false,
                aborted: false,
                subagent_id: Some("sub-mock-1".to_owned()),
                effective_model_tier: Some(req.model_tier.unwrap_or_default()),
                frontier_slot_busy: false,
                branch_group_id: req.branch_group_id,
            })
        }

        async fn spawn_background(&self, _ctx: &ToolContext, _req: SubagentRequest) -> CoreResult<String> {
            Ok("sub-mock-bg-1".to_owned())
        }
    }

    #[tokio::test]
    async fn spawn_subagent_validates_new_fields_and_propagates_metadata() {
        let tool = SpawnSubagentTool::new(Arc::new(TierMockDelegate));
        let spec = tool.spec();
        let props = spec
            .parameters_schema
            .get("properties")
            .and_then(Value::as_object)
            .expect("properties map");
        for key in ["model_tier", "resume_subagent_id", "branch_group_id", "cancel_siblings_on_success"] {
            assert!(props.contains_key(key), "missing schema field {key}");
        }
        let ctx = ToolContext::new(SessionId::new(), AgentId::new(), std::env::temp_dir());

        let sync_out = tool
            .execute(
                json!({
                    "task": "t",
                    "model_tier": "frontier",
                    "resume_subagent_id": "sub-worker-1",
                    "branch_group_id": "grp_1:v1",
                    "cancel_siblings_on_success": true
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(sync_out.metadata["subagent_id"], json!("sub-mock-1"));
        assert_eq!(sync_out.metadata["effective_model_tier"], json!("frontier"));
        assert_eq!(sync_out.metadata["branch_group_id"], json!("grp_1:v1"));

        let bg_out = tool
            .execute(json!({"task": "t", "background": true, "model_tier": "fast"}), &ctx)
            .await
            .unwrap();
        assert_eq!(bg_out.metadata["subagent_id"], json!("sub-mock-bg-1"));
        assert_eq!(bg_out.metadata["effective_model_tier"], json!("fast"));

        for bad in [
            json!({"task": "t", "model_tier": "ultra"}),
            json!({"task": "t", "resume_subagent_id": "../escape"}),
            json!({"task": "t", "resume_subagent_id": "sub/1"}),
            json!({"task": "t", "resume_subagent_id": "sub.1"}),
            json!({"task": "t", "branch_group_id": "bad space"}),
            json!({"task": "t", "branch_group_id": "a".repeat(129)}),
        ] {
            assert!(tool.execute(bad.clone(), &ctx).await.is_err(), "expected {bad} to fail");
        }
    }

    #[tokio::test]
    async fn parallel_subagent_budget_exceeded_preserves_sibling_results() {
        use crate::ToolScheduler;
        use qioqio_core::{
            CoreError, RegistryToolRunner, ToolCallId, ToolCallSpec, ToolDispatcher, ToolRegistry,
        };

        struct MixedOutcomeDelegate;

        #[async_trait]
        impl SubagentDelegate for MixedOutcomeDelegate {
            async fn spawn(
                &self,
                _ctx: &ToolContext,
                req: SubagentRequest,
            ) -> CoreResult<SubagentOutcome> {
                if req.task.contains("exhaust-budget") {
                    return Err(CoreError::BudgetExceeded(
                        "steps 40 >= limit 40".to_owned(),
                    ));
                }
                Ok(SubagentOutcome {
                    summary: "sibling-1 completed handoff report".to_owned(),
                    evidence_event_ids: vec!["ev-1".to_owned()],
                    file_line_refs: vec!["src/lib.rs:1".to_owned()],
                    used_steps: 3,
                    used_tokens: 120,
                    serialized_due_to_429: false,
                    aborted: false,
                    subagent_id: Some("sub-worker-1".to_owned()),
                    effective_model_tier: Some(req.model_tier.unwrap_or_default()),
                    frontier_slot_busy: false,
                    branch_group_id: req.branch_group_id,
                })
            }

            async fn spawn_background(
                &self,
                _ctx: &ToolContext,
                _req: SubagentRequest,
            ) -> CoreResult<String> {
                Ok("sub-bg-1".to_owned())
            }
        }

        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(SpawnSubagentTool::new(Arc::new(
            MixedOutcomeDelegate,
        ))))
        .unwrap();
        let runner = RegistryToolRunner(&reg);
        let scheduler = ToolScheduler::new();
        let ctx = ToolContext::new(SessionId::new(), AgentId::new(), std::env::temp_dir());

        let batch = vec![
            ToolCallSpec {
                call_id: ToolCallId::from_string("call-ok"),
                name: "spawn_subagent".to_owned(),
                arguments: json!({ "task": "audit module A" }),
                opaque_state: None,
            },
            ToolCallSpec {
                call_id: ToolCallId::from_string("call-budget"),
                name: "spawn_subagent".to_owned(),
                arguments: json!({ "task": "exhaust-budget module B" }),
                opaque_state: None,
            },
        ];

        // Parallel wave MUST NOT abort with Err(CoreError::BudgetExceeded); sibling result stays intact.
        let results = scheduler
            .dispatch_batch(batch, &ctx, &runner)
            .await
            .expect("child BudgetExceeded must not fatally abort parent ToolScheduler batch");
        assert_eq!(results.len(), 2);

        assert!(!results[0].output.is_error);
        assert!(
            results[0]
                .output
                .content
                .contains("sibling-1 completed handoff report"),
            "sibling output must be preserved: {}",
            results[0].output.content
        );

        assert!(results[1].output.is_error);
        let parsed: Value = serde_json::from_str(&results[1].output.content).unwrap();
        assert_eq!(parsed["status"], json!("budget_exceeded"));
        assert_eq!(parsed["aborted"], json!(true));
        assert!(
            parsed["error"]
                .as_str()
                .unwrap_or("")
                .contains("steps 40 >= limit 40"),
            "structured error must preserve budget reason: {parsed}"
        );
    }
}
