use std::collections::HashMap;

use serde::{Deserialize, Serialize};

pub type ProjectId = String;
pub type ThreadId = String;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    System,
    Light,
    #[default]
    Dark,
}

impl ThemePreference {
    /// Resolves whether the dark (Obsidian Dark) palette should be rendered given OS appearance.
    pub fn resolve_dark(self, system_is_dark: bool) -> bool {
        match self {
            Self::System => system_is_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
            Self::System => Self::Light,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Studio Light",
            Self::Dark => "Obsidian Dark",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiDensity {
    #[default]
    Comfortable,
    Compact,
}

impl UiDensity {
    pub fn toggle(self) -> Self {
        match self {
            Self::Comfortable => Self::Compact,
            Self::Compact => Self::Comfortable,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Comfortable => "Comfortable",
            Self::Compact => "Compact",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffViewMode {
    #[default]
    Unified,
    Split,
}

impl DiffViewMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unified => "Unified",
            Self::Split => "Split",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffScope {
    #[default]
    Uncommitted,
    Checkpoint(usize),
    BranchVsMain,
}

impl DiffScope {
    pub fn label(&self) -> String {
        match self {
            Self::Uncommitted => "All Uncommitted".to_string(),
            Self::Checkpoint(n) => format!("Checkpoint #{n}"),
            Self::BranchVsMain => "Branch vs main".to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    #[default]
    Idle,
    Thinking,
    Streaming,
    RunningTools,
    PendingApproval,
    WaitingUserInput,
    PlanReview,
    Error,
    Completed,
}

impl SessionStatus {
    pub const ALL: [Self; 9] = [
        Self::Idle,
        Self::Thinking,
        Self::Streaming,
        Self::RunningTools,
        Self::PendingApproval,
        Self::WaitingUserInput,
        Self::PlanReview,
        Self::Error,
        Self::Completed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Thinking => "Thinking",
            Self::Streaming => "Streaming",
            Self::RunningTools => "Running Tools",
            Self::PendingApproval => "Needs Approval",
            Self::WaitingUserInput => "Needs Input",
            Self::PlanReview => "Plan Review",
            Self::Error => "Error",
            Self::Completed => "Completed",
        }
    }

    pub fn is_active_work(self) -> bool {
        matches!(self, Self::Thinking | Self::Streaming | Self::RunningTools)
    }

    pub fn needs_attention(self) -> bool {
        matches!(
            self,
            Self::PendingApproval | Self::WaitingUserInput | Self::PlanReview | Self::Error
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarFilter {
    #[default]
    All,
    Working,
    NeedsInput,
    Done,
}

impl SidebarFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Working, Self::NeedsInput, Self::Done];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Working => "Working",
            Self::NeedsInput => "Attention",
            Self::Done => "Done",
        }
    }

    pub fn matches(self, status: SessionStatus) -> bool {
        match self {
            Self::All => true,
            Self::Working => status.is_active_work(),
            Self::NeedsInput => status.needs_attention(),
            Self::Done => matches!(status, SessionStatus::Completed | SessionStatus::Idle),
        }
    }
}

/// 3-tier execution mode matching qioqio-harness `WorkMode` & T3 Code permission modes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkMode {
    #[default]
    Act,
    Plan,
    Auto,
}

impl WorkMode {
    pub const ALL: [Self; 3] = [Self::Act, Self::Plan, Self::Auto];

    pub fn next(self) -> Self {
        match self {
            Self::Act => Self::Plan,
            Self::Plan => Self::Auto,
            Self::Auto => Self::Act,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Act => "Act",
            Self::Plan => "Plan",
            Self::Auto => "Auto",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Act => "Act · Supervised",
            Self::Plan => "Plan · Read-Only",
            Self::Auto => "Auto · Full Access",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    #[default]
    High,
    Max,
}

impl ReasoningEffort {
    pub const ALL: [Self; 4] = [Self::Low, Self::Medium, Self::High, Self::Max];

    pub fn next(self) -> Self {
        match self {
            Self::Low => Self::Medium,
            Self::Medium => Self::High,
            Self::High => Self::Max,
            Self::Max => Self::Low,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Max => "Max",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkspaceStrategy {
    Local,
    Worktree { branch: String, path: String },
}

impl WorkspaceStrategy {
    pub fn short_badge(&self) -> String {
        match self {
            Self::Local => "local".to_string(),
            Self::Worktree { branch, .. } => format!("wt:{branch}"),
        }
    }

    pub fn is_worktree(&self) -> bool {
        matches!(self, Self::Worktree { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    pub root_path: String,
    pub default_branch: String,
    pub git_remote: String,
    pub collapsed: bool,
}

impl Project {
    /// Two-letter monogram badge matching T3 Code's project icon (e.g. `QH`, `T3`, `AB`).
    pub fn monogram(&self) -> String {
        let parts: Vec<&str> = self
            .name
            .split(['-', '_', ' '])
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() >= 2 {
            let a = parts[0].chars().next().unwrap_or('P');
            let b = parts[1].chars().next().unwrap_or('R');
            format!("{a}{b}").to_ascii_uppercase()
        } else {
            self.name
                .chars()
                .take(2)
                .collect::<String>()
                .to_ascii_uppercase()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    pub id: ThreadId,
    pub project_id: ProjectId,
    pub title: String,
    pub pinned: bool,
    pub status: SessionStatus,
    pub work_mode: WorkMode,
    pub workspace_strategy: WorkspaceStrategy,
    pub model_id: String,
    pub reasoning_effort: ReasoningEffort,
    pub context_used_tokens: u64,
    pub context_limit_tokens: u64,
    pub diff_added: usize,
    pub diff_removed: usize,
    pub updated_at: String,
    pub unread: bool,
}

impl Thread {
    pub fn context_ratio(&self) -> f32 {
        if self.context_limit_tokens == 0 {
            return 0.0;
        }
        (self.context_used_tokens as f32 / self.context_limit_tokens as f32).clamp(0.0, 1.0)
    }

    pub fn context_percent(&self) -> u8 {
        (self.context_ratio() * 100.0).round() as u8
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextChipKind {
    File,
    Skill,
    PullRequest,
    Paste,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextChip {
    pub id: String,
    pub kind: ContextChipKind,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Search,
    Edit,
    Write,
    Bash,
    SubAgent,
    Mcp,
}

impl ToolKind {
    pub const ALL: [Self; 7] = [
        Self::Read,
        Self::Search,
        Self::Edit,
        Self::Write,
        Self::Bash,
        Self::SubAgent,
        Self::Mcp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Search => "Search",
            Self::Edit => "Edit",
            Self::Write => "Write",
            Self::Bash => "Terminal",
            Self::SubAgent => "Sub-Agent",
            Self::Mcp => "MCP Tool",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Success,
    Failed,
}

impl ToolStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Success => "Done",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkLogEntry {
    pub id: String,
    pub kind: ToolKind,
    pub title: String,
    pub target: String,
    pub status: ToolStatus,
    pub duration_ms: u64,
    pub summary: String,
    pub detail_output: String,
    pub expanded: bool,
    pub diff_stats: Option<(usize, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingBlock {
    pub text: String,
    pub duration_ms: u64,
    pub expanded: bool,
    pub is_active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalTier {
    Standard,
    HighRisk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowSession,
    Deny,
}

impl ApprovalDecision {
    pub fn label(self) -> &'static str {
        match self {
            Self::AllowOnce => "Allowed Once",
            Self::AllowSession => "Allowed for Session",
            Self::Deny => "Denied",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub id: String,
    pub title: String,
    pub completed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    Approved,
    Implementing,
    Rejected,
}

impl PlanStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "Awaiting Review",
            Self::Approved => "Approved",
            Self::Implementing => "Implementing",
            Self::Rejected => "Revision Requested",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    RateLimit429,
    ContextOverflow,
    SandboxTimeout,
    AuthExpired,
}

impl ErrorKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::RateLimit429 => "HTTP 429",
            Self::ContextOverflow => "CONTEXT LIMIT",
            Self::SandboxTimeout => "SANDBOX TIMEOUT",
            Self::AuthExpired => "AUTH EXPIRED",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineItem {
    UserMessage {
        id: String,
        text: String,
        chips: Vec<ContextChip>,
        timestamp: String,
    },
    AssistantTurn {
        id: String,
        model_id: String,
        thinking: Option<ThinkingBlock>,
        work_log: Vec<WorkLogEntry>,
        work_log_collapsed: bool,
        markdown: String,
        is_streaming: bool,
        duration_ms: u64,
        tokens_in: u64,
        tokens_out: u64,
        cached_tokens: u64,
        cost_usd: f64,
    },
    CheckpointMarker {
        id: String,
        turn_index: usize,
        git_ref: String,
        files_changed: usize,
        added: usize,
        removed: usize,
        summary: String,
    },
    ApprovalCard {
        id: String,
        tier: ApprovalTier,
        tool_name: String,
        target: String,
        preview: String,
        reason: String,
        resolution: Option<ApprovalDecision>,
    },
    AskUserCard {
        id: String,
        question: String,
        options: Vec<QuestionOption>,
        multi_select: bool,
        selected_ids: Vec<String>,
        custom_note: String,
        submitted: bool,
    },
    ProposedPlanCard {
        id: String,
        title: String,
        markdown: String,
        steps: Vec<PlanStep>,
        status: PlanStatus,
    },
    ErrorBanner {
        id: String,
        error_kind: ErrorKind,
        title: String,
        detail: String,
        recoverable: bool,
        dismissed: bool,
    },
}

impl TimelineItem {
    pub fn id(&self) -> &str {
        match self {
            Self::UserMessage { id, .. }
            | Self::AssistantTurn { id, .. }
            | Self::CheckpointMarker { id, .. }
            | Self::ApprovalCard { id, .. }
            | Self::AskUserCard { id, .. }
            | Self::ProposedPlanCard { id, .. }
            | Self::ErrorBanner { id, .. } => id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
}

impl FileChangeStatus {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Renamed => "R",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub id: String,
    pub header: String,
    pub staged: bool,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    pub id: String,
    pub path: String,
    pub status: FileChangeStatus,
    pub staged: bool,
    pub language: String,
    pub added: usize,
    pub removed: usize,
    pub hunks: Vec<DiffHunk>,
    pub checkpoint_turn: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: String,
    pub text: String,
    pub created_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub display_name: String,
    pub provider: String,
    pub short_badge: String,
    pub context_limit: u64,
    pub supports_reasoning: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashCommandDef {
    pub command: &'static str,
    pub description: &'static str,
    pub shortcut: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToastMessage {
    pub id: String,
    pub level: ToastLevel,
    pub title: String,
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarViewMode {
    #[default]
    Workbench,
    Projects,
}

impl SidebarViewMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Workbench => Self::Projects,
            Self::Projects => Self::Workbench,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RightDockTab {
    SurfacePicker,
    Files,
    #[default]
    Diff,
    SessionTree,
    DevPanel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevPanelTab {
    #[default]
    Presets,
    State,
    Inject,
    Layout,
    Inspectors,
}

impl DevPanelTab {
    pub const ALL: [Self; 5] = [
        Self::Presets,
        Self::State,
        Self::Inject,
        Self::Layout,
        Self::Inspectors,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Presets => "Presets",
            Self::State => "State",
            Self::Inject => "Inject",
            Self::Layout => "Layout",
            Self::Inspectors => "Inspect",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetId {
    #[default]
    IdleWorkspace,
    ActiveStreamingTurn,
    ToolExecutionStorm,
    PendingStandardApproval,
    PendingHighRiskApproval,
    ClarifyingQuestion,
    PlanModeReview,
    MultiFileDiffAndCheckpoints,
    ErrorRateLimitRecovery,
    EmptyFirstRun,
}

impl PresetId {
    pub const ALL: [Self; 10] = [
        Self::IdleWorkspace,
        Self::ActiveStreamingTurn,
        Self::ToolExecutionStorm,
        Self::PendingStandardApproval,
        Self::PendingHighRiskApproval,
        Self::ClarifyingQuestion,
        Self::PlanModeReview,
        Self::MultiFileDiffAndCheckpoints,
        Self::ErrorRateLimitRecovery,
        Self::EmptyFirstRun,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::IdleWorkspace => "Idle Workspace",
            Self::ActiveStreamingTurn => "Active Streaming Turn",
            Self::ToolExecutionStorm => "Tool Execution Storm",
            Self::PendingStandardApproval => "Pending Standard Approval",
            Self::PendingHighRiskApproval => "Pending High-Risk Approval",
            Self::ClarifyingQuestion => "Clarifying Question (AskUser)",
            Self::PlanModeReview => "Plan Mode Review",
            Self::MultiFileDiffAndCheckpoints => "Multi-File Diff & Checkpoints",
            Self::ErrorRateLimitRecovery => "Error & Rate-Limit Recovery",
            Self::EmptyFirstRun => "Empty / First-Run Onboarding",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::IdleWorkspace => "3 projects, 7 multi-status threads, worktree badges & history",
            Self::ActiveStreamingTurn => "Live token-by-token markdown, code fence & thinking stream",
            Self::ToolExecutionStorm => "Parallel Read/Search/Edit/Bash/Sub-Agent work-log execution",
            Self::PendingStandardApproval => "Amber supervised approval banner awaiting Allow/Deny",
            Self::PendingHighRiskApproval => "Red high-risk danger banner with explicit confirmation",
            Self::ClarifyingQuestion => "Interactive multi-option AskUser clarification card",
            Self::PlanModeReview => "Read-only Plan mode with checklist & Approve/Implement CTA",
            Self::MultiFileDiffAndCheckpoints => "Opens DiffPanel with Rust/TS/TOML hunks + 3 checkpoints",
            Self::ErrorRateLimitRecovery => "HTTP 429 & context warning banners with retry controls",
            Self::EmptyFirstRun => "Zero-thread welcome hero with starter prompt cards",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub projects: Vec<Project>,
    pub threads: Vec<Thread>,
    pub active_thread_id: Option<ThreadId>,
    pub timelines: HashMap<ThreadId, Vec<TimelineItem>>,
    pub diffs: HashMap<ThreadId, Vec<DiffFile>>,
    pub queued_messages: HashMap<ThreadId, Vec<QueuedMessage>>,
    pub open_diff_panel: bool,
    pub open_terminal: bool,
}
