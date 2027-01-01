//! Headless UI protocol contracts: pure semantic data flowing between a
//! [`crate::ui_core::UiController`] and a rendering frontend.
//!
//! This module (and every module under `ui_core/`) is **rendering-free by
//! construction**: it must never import `ratatui`, `iocraft`, `crossterm`
//! drawing types, or hard-code ANSI escape sequences. Frontends consume these
//! types one-way and decide how to paint them.

use crate::ui_core::output_drawer::ExpandableOutputEntry;
use crate::ui_core::semantic_blocks::SemanticBlock;

/// 4-tier execution mode cycled via `Shift+Tab` or `/mode [act|plan|auto|full_access]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkMode {
    /// Standard read/write execution with tiered HITL approvals.
    #[default]
    Act,
    /// Read-only planning mode (blocks write & side-effect execution tools).
    Plan,
    /// Auto-approves `Standard` tier requests while strictly preserving
    /// `HighRisk` red banner + default-Deny + 2-stage confirmation.
    Auto,
    /// Bypasses all approval prompts (including `HighRisk` commands and external reads).
    FullAccess,
}

impl WorkMode {
    pub fn next(self) -> Self {
        match self {
            Self::Act => Self::Plan,
            Self::Plan => Self::Auto,
            Self::Auto => Self::FullAccess,
            Self::FullAccess => Self::Act,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Act => "act",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::FullAccess => "full_access",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Act => "⏵ act",
            Self::Plan => "⏸ plan",
            Self::Auto => "⏵⏵ auto",
            Self::FullAccess => "⚡ full",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "act" | "normal" | "default" => Some(Self::Act),
            "plan" | "plan-mode" | "plan_mode" => Some(Self::Plan),
            "auto" => Some(Self::Auto),
            "full_access" | "full-access" | "fullaccess" | "yolo" => Some(Self::FullAccess),
            _ => None,
        }
    }
}

/// User intent flowing frontend -> controller over `UiAction` channels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiAction {
    /// Submits raw composer text. The controller expands registered paste
    /// capsule labels back to their full payloads before dispatching, and
    /// recognizes `/` slash commands versus plain conversation turns.
    SubmitInput { raw_text: String },
    /// Interrupts the active generation / tool execution turn.
    CancelActiveTurn,
    /// Answers a pending [`ApprovalPrompt`] (see `UiViewSnapshot::active_approval`).
    ResolveApproval { id: u64, decision: ApprovalDecision },
    /// Answers a pending [`AskUserPrompt`] (see `UiViewSnapshot::active_ask_user`).
    /// An empty answer falls back to the prompt's default option when present.
    ResolveAskUser { id: u64, answer: String },
    /// Declines/dismisses a single pending [`AskUserPrompt`] without cancelling
    /// the entire active turn.
    CancelAskUser { id: u64 },
    /// Answers a pending [`ConfirmPrompt`] (see `UiViewSnapshot::active_confirm`):
    /// `accept` drives the confirm leg, rejection drops the pending payload.
    ResolveConfirm { id: u64, accept: bool },
    /// Runs a slash command chosen from the command palette, e.g.
    /// `command_id: "/model"`, `args: Some("gpt-5")`. Routing goes through the
    /// same slash pipeline as `SubmitInput`.
    ExecuteCommandPalette { command_id: String, args: Option<String> },
    /// Registers a paste capsule the frontend folded locally, so the controller
    /// can losslessly expand its label back to `raw_text` on submit.
    RegisterPaste { label: String, raw_text: String },
    /// Cycles the 3-tier work mode (`Act` -> `Plan` -> `Auto` -> `Act`)
    /// without clearing or disturbing composer draft/cursor state.
    CycleWorkMode,
    /// Explicitly selects a 3-tier work mode (`Act` | `Plan` | `Auto`).
    SetWorkMode(WorkMode),
    /// Cleanly tears down the session (sandbox teardown included) and ends the
    /// protocol session with `UiEvent::Shutdown`.
    Quit,
}

/// Operator decision for a pending approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// Approve this single request only.
    AllowOnce,
    /// Approve and remember the tool for the rest of the session: identical
    /// follow-up approvals are auto-granted without re-prompting.
    AllowSession,
    /// Deny the request (fail-closed).
    Deny,
}

/// Which confirmation flow a [`ConfirmPrompt`] belongs to. All of them are
/// y/n decisions the legacy frontends asked interactively after a slash
/// command produced a pending payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmKind {
    /// Natural-language `/settings` diff awaiting apply.
    SettingsDiff,
    /// `/distill` skill draft awaiting write-out.
    Distill,
    /// `/curate` evolution plan awaiting execution.
    Curate,
    /// Distilled skill patch awaiting install.
    SkillPatch,
    /// Session-repair prompt (heal from a corrupt session).
    Repair,
}

/// A pending confirmation the frontend renders as an accept/reject prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmPrompt {
    pub id: u64,
    pub kind: ConfirmKind,
    /// Human-readable preview of exactly what accepting would do (the same
    /// text the legacy frontends printed before their y/n prompt).
    pub preview: String,
}

/// Severity for [`crate::ui_core::semantic_blocks::SemanticBlock::SystemNoticeBlock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

/// Risk tier rendered by the frontend to pick approval affordances.
///
/// `Standard` prompts default-focus "allow"; `HighRisk` prompts highlight
/// "deny" and require an explicit confirmation keystroke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalTier {
    Standard,
    HighRisk,
}

/// Structured, tiered approval prompt. The frontend needs no knowledge of the
/// underlying safety rules: it renders `tier` / `target` / `reason` as-is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalPrompt {
    pub id: u64,
    pub tier: ApprovalTier,
    pub tool_name: String,
    /// One-line human summary of what would run / change (e.g. `rm -rf build`).
    pub target: String,
    pub reason: String,
    /// Label describing what `AllowSession` would grant (e.g. `bash_pty` for
    /// the rest of this session).
    pub session_scope_label: String,
}

/// Free-form `ask_user` HITL prompt surfaced to the frontend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskUserPrompt {
    pub id: u64,
    pub question: String,
    pub options: Vec<String>,
    pub default_option: Option<String>,
    pub high_risk: bool,
}

/// Live phase of the current turn, mirrored into `UiViewSnapshot` and emitted
/// as `UiEvent::TurnPhase` on every transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TurnPhase {
    #[default]
    Idle,
    /// A turn was submitted; the model is reasoning.
    Thinking,
    /// Tokens are being produced.
    Streaming,
    /// A tool call is executing.
    RunningTool,
    /// An approval / ask-user prompt is blocking the turn.
    WaitingApproval,
}

/// Sandbox tier badge for the HUD (mirrors `m06` `SandboxMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxBadge {
    Guard,
    Strict,
    Off,
}

/// Aggregate token-budget health for the HUD.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TokenBudgetStatus {
    #[default]
    Ok,
    /// Crossed 80% of the configured budget.
    NearLimit,
    /// Crossed 100% of the configured budget.
    Exceeded,
}

/// Aggregated tool-call activity badge shown on the `claude-hud` tool ribbon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HudToolActivity {
    pub name: String,
    pub count: usize,
    pub running: usize,
    pub failed: usize,
}

/// Recent or active subagent row shown in the `claude-hud` footer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HudSubagentActivity {
    pub call_id: String,
    pub name: String,
    pub summary: String,
    pub step: Option<u64>,
    pub running: bool,
    pub failed: bool,
    pub elapsed_ms: Option<u64>,
}

/// Real-time, read-only view state broadcast on a `tokio::sync::watch` channel.
/// Drives bottom-bar HUD and floating layers without touching the transcript.
#[derive(Clone, Debug, PartialEq)]
pub struct UiViewSnapshot {
    pub work_mode: WorkMode,
    /// Active scenario ID (`minimal`, `software-dev`, `code-audit`, `cyber`, `general-collab-proposal`).
    pub scenario_id: String,
    pub model_id: String,
    pub provider: String,
    pub reasoning_effort: Option<String>,
    /// Profile default reasoning effort; HUD omits `(effort)` when active matches default.
    pub default_reasoning_effort: Option<String>,
    /// Estimated context-window occupancy (0.0 - 100.0), when computable.
    pub context_usage_pct: Option<f32>,
    pub token_budget_status: TokenBudgetStatus,
    pub sandbox_badge: SandboxBadge,
    /// Raw sandbox backend label (e.g. `process`, `docker`, `os`), when known.
    pub sandbox_backend: Option<String>,
    /// Count of loaded project rule files (e.g. `AGENTS.md`, `CLAUDE.md`).
    pub rules_count: usize,
    /// Count of active harness modules (`m01..m13`).
    pub active_modules_count: usize,
    /// Count of connected/configured MCP servers (hidden in HUD when 0).
    pub mcp_server_count: usize,
    /// Count of currently loaded/activated skills (hidden in HUD when 0).
    pub loaded_skills_count: usize,
    /// Session elapsed wall-clock seconds shown by the HUD stopwatch (`⏱`).
    pub session_elapsed_secs: u64,
    /// Aggregated per-tool call counts & running indicators for the tool ribbon.
    pub tool_activity: Vec<HudToolActivity>,
    /// Recent/active subagent rows (`✓ Explore: ... (5s)`).
    pub subagent_activity: Vec<HudSubagentActivity>,
    /// Optional todo/task completion summary `(completed, total)`.
    pub todo_progress: Option<(usize, usize)>,
    /// Optional active `M04::FrontierMatrix` coverage summary `(covered, total)`.
    pub frontier_progress: Option<(usize, usize)>,
    /// True once at least one foldable `ToolCall` / `Thinking` output is cached for `Ctrl+O`.
    pub has_foldable_output: bool,
    pub turn_phase: TurnPhase,
    pub active_approval: Option<ApprovalPrompt>,
    pub active_ask_user: Option<AskUserPrompt>,
    /// Pending y/n confirmation (settings diff / distill / curate / skill
    /// patch / repair), when one is open.
    pub active_confirm: Option<ConfirmPrompt>,
}

impl Default for UiViewSnapshot {
    fn default() -> Self {
        Self {
            work_mode: WorkMode::Act,
            scenario_id: "minimal".to_owned(),
            model_id: String::new(),
            provider: String::new(),
            reasoning_effort: None,
            default_reasoning_effort: None,
            context_usage_pct: None,
            token_budget_status: TokenBudgetStatus::Ok,
            sandbox_badge: SandboxBadge::Guard,
            sandbox_backend: None,
            rules_count: 0,
            active_modules_count: 0,
            mcp_server_count: 0,
            loaded_skills_count: 0,
            session_elapsed_secs: 0,
            tool_activity: Vec::new(),
            subagent_activity: Vec::new(),
            todo_progress: None,
            frontier_progress: None,
            has_foldable_output: false,
            turn_phase: TurnPhase::Idle,
            active_approval: None,
            active_ask_user: None,
            active_confirm: None,
        }
    }
}

/// Fallback context-window estimate when no override is configured.
pub const DEFAULT_CONTEXT_WINDOW_TOKENS: u64 = 200_000;
/// Threshold for the HUD token-budget health.
const BUDGET_NEAR_LIMIT_RATIO: f64 = 0.8;

impl UiViewSnapshot {
    /// Records a model id (when non-blank) and derives its provider prefix
    /// (`provider/model` → `provider`).
    pub fn note_model(&mut self, model: &str) {
        if model.trim().is_empty() {
            return;
        }
        self.model_id = model.to_owned();
        self.provider =
            model.split('/').next().filter(|_| model.contains('/')).unwrap_or_default().to_owned();
    }

    /// Records context-window occupancy (0-100%) from observed usage tokens.
    pub fn note_input_tokens(&mut self, input_tokens: u64, window_tokens: u64) {
        let window = window_tokens.max(1) as f32;
        self.context_usage_pct = Some((input_tokens as f32 / window * 100.0).clamp(0.0, 100.0));
    }

    /// Grades token-budget health from a usage/max ratio.
    pub fn note_budget_ratio(&mut self, ratio: f64) {
        self.token_budget_status = if ratio >= 1.0 {
            TokenBudgetStatus::Exceeded
        } else if ratio >= BUDGET_NEAR_LIMIT_RATIO {
            TokenBudgetStatus::NearLimit
        } else {
            TokenBudgetStatus::Ok
        };
    }
}

/// Live-streaming increments for the frontend's bottom dynamic region.
///
/// Native model updates arrive here during the response. A tool preview
/// describes generation progress and the persisted tool events describe
/// execution. The finalized assistant blocks come from validated responses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamingDelta {
    /// Incremental reasoning/thinking chunk.
    ThinkingDelta(String),
    /// Incremental assistant text chunk.
    TextDelta(String),
    /// A model is building a tool call, or a finalized call started execution.
    ToolCallProgress {
        call_id: String,
        tool_name: String,
        concise_title: String,
    },
}

/// Downstream events flowing controller -> frontend over `UiEvent` channels.
///
/// `CommitBlock(SemanticBlock)` entries are immutable once emitted and append
/// naturally to an inline scrollback; `StreamingDelta` items render in the
/// transient bottom region.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    StreamingDelta(StreamingDelta),
    /// The transient preview was finalized or discarded.
    ClearStreamingPreview,
    CommitBlock(SemanticBlock),
    /// Full untruncated `ToolCall` / `Thinking` payload cached for the `Ctrl+O` inline drawer.
    OutputExpandable(ExpandableOutputEntry),
    /// The turn phase changed (mirrors the `watch` snapshot for event-driven UIs).
    TurnPhase(TurnPhase),
    /// A new approval prompt is pending (also mirrored in the snapshot).
    ApprovalRequested(ApprovalPrompt),
    /// A pending approval was resolved (`approved == false` includes deny and
    /// fail-closed cancellation).
    ApprovalResolved { id: u64, approved: bool },
    /// A new `ask_user` prompt is pending (also mirrored in the snapshot).
    AskUser(AskUserPrompt),
    /// A pending ask-user prompt closed: `answered == true` carries the
    /// chosen answer, `false` covers cancellation and fail-closed paths.
    AskUserResolved { id: u64, answered: bool },
    /// A confirmation flow is pending (also mirrored in the snapshot as
    /// `active_confirm`).
    ConfirmRequested(ConfirmPrompt),
    /// A pending confirmation was resolved; `accept == false` covers explicit
    /// rejection and cancellation.
    ConfirmResolved { id: u64, accept: bool },
    /// The transcript view should be reset (`/clear`, `/new`, resume reload);
    /// subsequent `CommitBlock`s rebuild it.
    HistoryReset,
    /// Session fully torn down; the frontend may exit.
    Shutdown,
}
