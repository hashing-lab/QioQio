use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::i18n::{Locale, tr};

pub type ProjectId = String;
pub type ThreadId = String;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeFamily {
    Light,
    Night,
    #[default]
    QioQio,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedTheme {
    Light,
    Night,
    #[default]
    QioQioCream,
    QioQioMidnight,
}

impl ResolvedTheme {
    #[must_use]
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Night | Self::QioQioMidnight)
    }

    #[must_use]
    pub const fn family(self) -> ThemeFamily {
        match self {
            Self::Light => ThemeFamily::Light,
            Self::Night => ThemeFamily::Night,
            Self::QioQioCream | Self::QioQioMidnight => ThemeFamily::QioQio,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Light => tr(locale, "Light", "经典白色"),
            Self::Night => tr(locale, "Night", "经典黑色"),
            Self::QioQioCream => "QioQio Cream",
            Self::QioQioMidnight => "QioQio Midnight",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[serde(alias = "white")]
    Light,
    #[serde(alias = "night", alias = "black")]
    Dark,
    #[default]
    #[serde(rename = "cream", alias = "qioqio_cream")]
    QioQioCream,
    #[serde(rename = "midnight", alias = "qioqio_midnight")]
    QioQioMidnight,
    #[serde(alias = "qioqio_system")]
    System,
}

impl ThemePreference {
    /// Resolves to one of the 4 concrete theme palettes (`Light`, `Night`, `QioQioCream`, `QioQioMidnight`).
    #[must_use]
    pub const fn resolve(self, system_is_dark: bool) -> ResolvedTheme {
        match self {
            Self::Light => ResolvedTheme::Light,
            Self::Dark => ResolvedTheme::Night,
            Self::QioQioCream => ResolvedTheme::QioQioCream,
            Self::QioQioMidnight => ResolvedTheme::QioQioMidnight,
            Self::System => {
                if system_is_dark {
                    ResolvedTheme::QioQioMidnight
                } else {
                    ResolvedTheme::QioQioCream
                }
            }
        }
    }

    /// Resolves whether a dark palette should be rendered given OS appearance.
    #[must_use]
    pub const fn resolve_dark(self, system_is_dark: bool) -> bool {
        self.resolve(system_is_dark).is_dark()
    }

    #[must_use]
    pub const fn family(self) -> ThemeFamily {
        match self {
            Self::Light => ThemeFamily::Light,
            Self::Dark => ThemeFamily::Night,
            Self::QioQioCream | Self::QioQioMidnight | Self::System => ThemeFamily::QioQio,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::QioQioCream | Self::System => Self::QioQioMidnight,
            Self::QioQioMidnight => Self::QioQioCream,
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Night",
            Self::QioQioCream => "QioQio Cream",
            Self::QioQioMidnight => "QioQio Midnight",
            Self::System => "QioQio (System)",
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
    TaskWorktree {
        task_id: String,
        branch: String,
        path: String,
    },
}

impl DiffScope {
    pub fn label(&self) -> String {
        self.label_for(Locale::EnUs)
    }

    pub fn label_for(&self, locale: Locale) -> String {
        match self {
            Self::Uncommitted => tr(locale, "All Uncommitted", "全部未提交").to_owned(),
            Self::Checkpoint(n) => match locale {
                Locale::EnUs => format!("Checkpoint #{n}"),
                Locale::ZhCn => format!("检查点 #{n}"),
            },
            Self::BranchVsMain => tr(locale, "Branch vs main", "分支与 main 变更").to_owned(),
            Self::TaskWorktree {
                task_id, branch, ..
            } => {
                let label = if branch.trim().is_empty() {
                    task_id.as_str()
                } else {
                    branch.as_str()
                };
                match locale {
                    Locale::EnUs => format!("Task · {label}"),
                    Locale::ZhCn => format!("任务 · {label}"),
                }
            }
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
        self.label_for(Locale::EnUs)
    }

    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Idle => tr(locale, "Idle", "空闲"),
            Self::Thinking => tr(locale, "Thinking", "思考中"),
            Self::Streaming => tr(locale, "Streaming", "生成中"),
            Self::RunningTools => tr(locale, "Running Tools", "执行工具中"),
            Self::PendingApproval => tr(locale, "Needs Approval", "待审批"),
            Self::WaitingUserInput => tr(locale, "Needs Input", "待回复"),
            Self::PlanReview => tr(locale, "Plan Review", "方案评审"),
            Self::Error => tr(locale, "Error", "执行失败"),
            Self::Completed => tr(locale, "Completed", "已完成"),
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

/// 4-tier execution mode matching qioqio-harness `WorkMode` permission modes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkMode {
    #[default]
    Act,
    Plan,
    Auto,
    FullAccess,
}

impl WorkMode {
    pub const ALL: [Self; 4] = [Self::Act, Self::Plan, Self::Auto, Self::FullAccess];

    pub fn next(self) -> Self {
        match self {
            Self::Act => Self::Plan,
            Self::Plan => Self::Auto,
            Self::Auto => Self::FullAccess,
            Self::FullAccess => Self::Act,
        }
    }

    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Act => tr(locale, "Act", "执行前确认"),
            Self::Plan => tr(locale, "Plan", "仅规划"),
            Self::Auto => tr(locale, "Auto", "自动"),
            Self::FullAccess => tr(locale, "Full Access", "完全访问"),
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Act => "Act · Supervised",
            Self::Plan => "Plan · Read-Only",
            Self::Auto => "Auto · Standard Tools",
            Self::FullAccess => "Full Access · No Approvals",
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
        self.label_for(Locale::EnUs)
    }

    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Low => tr(locale, "Low", "低"),
            Self::Medium => tr(locale, "Medium", "中"),
            Self::High => tr(locale, "High", "高"),
            Self::Max => tr(locale, "Max", "最高"),
        }
    }

    #[must_use]
    pub const fn as_cli_arg(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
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
        self.short_badge_for(Locale::EnUs)
    }

    pub fn short_badge_for(&self, locale: Locale) -> String {
        match self {
            Self::Local => tr(locale, "local", "本地").to_owned(),
            Self::Worktree { branch, .. } => format!("wt:{branch}"),
        }
    }

    pub fn is_worktree(&self) -> bool {
        matches!(self, Self::Worktree { .. })
    }
}

/// Reserved system project ID backing `"No Project"` / `"不在项目中工作"` sessions.
///
/// Keeping a hidden sentinel row in SQLite `projects` preserves the `threads.project_id`
/// foreign-key constraint while allowing project-free sessions to run inside isolated
/// per-session `~/.qioqio/workspaces/<thread_id>/` directories.
pub const NO_PROJECT_ID: &str = "__qioqio_no_project__";

/// Execution location chosen on the Composer Top Context Shelf (or Create Project modal).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionLocationKind {
    #[default]
    Local,
    RemoteSsh,
}

impl ExecutionLocationKind {
    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Local => tr(locale, "This Computer", "此电脑"),
            Self::RemoteSsh => tr(locale, "Remote SSH", "远程 SSH"),
        }
    }

    #[must_use]
    pub const fn subtitle_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Local => tr(locale, "Runs on this machine", "在此设备上运行"),
            Self::RemoteSsh => tr(locale, "Runs on a remote host via SSH", "通过 SSH 在远程主机运行"),
        }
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
    /// Project-level hot-pluggable Harness module overrides (`module_id -> enabled`).
    #[serde(default)]
    pub module_overrides: BTreeMap<String, bool>,
    /// Project-level per-module option overrides (`"<module_id>.<toml_key>" -> bool`).
    #[serde(default)]
    pub module_option_overrides: BTreeMap<String, bool>,
    /// Optional SSH host destination (e.g. `user@gpu-box:2222`) when this project lives on a
    /// remote `qioqio-remote-server` instead of the local filesystem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_host_id: Option<String>,
}

impl Project {
    /// Returns `true` when this row is the hidden system sentinel for project-free sessions.
    #[must_use]
    pub fn is_no_project_sentinel(&self) -> bool {
        self.id == NO_PROJECT_ID
    }

    /// Constructs the hidden system sentinel project row backing project-free sessions.
    #[must_use]
    pub fn no_project_sentinel() -> Self {
        Self {
            id: NO_PROJECT_ID.to_owned(),
            name: "No Project".to_owned(),
            root_path: String::new(),
            default_branch: String::new(),
            git_remote: String::new(),
            collapsed: false,
            module_overrides: BTreeMap::new(),
            module_option_overrides: BTreeMap::new(),
            remote_host_id: None,
        }
    }

    /// Returns `true` when this project is backed by a remote SSH host (`qioqio-remote-server`).
    #[must_use]
    pub fn is_remote(&self) -> bool {
        self.remote_host_id
            .as_deref()
            .is_some_and(|h| !h.trim().is_empty())
    }
    /// Two-letter monogram badge for the project icon (e.g. `QH`, `QC`, `AB`).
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

/// Distinguishes where a thread's displayed context telemetry originated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextUsageSource {
    RuntimeActualAndEstimated,
    RuntimeEstimatedOnly,
    LastRequestOnly,
    PresetFixture,
    Unknown,
}

/// Truthful separation of latest single-request input tokens, cumulative turn input tokens,
/// active context estimate, and known model context window capacity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextUsageView {
    pub source: ContextUsageSource,
    /// Prompt input tokens from the single latest model request.
    pub last_input_tokens: Option<u64>,
    /// Cumulative prompt input tokens summed across all model requests in the latest turn.
    pub last_turn_input_tokens: Option<u64>,
    pub active_context_est_tokens: Option<u64>,
    pub limit_tokens: Option<u64>,
    pub percent: Option<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadTitleSource {
    /// Initial draft (`"New thread"`) or provisional first-prompt snippet awaiting AI naming.
    #[default]
    Provisional,
    /// Generated asynchronously by AI from actual conversation content.
    AutoGenerated,
    /// Explicitly renamed by the user — locked so AI never overwrites it.
    UserLocked,
}

impl ThreadTitleSource {
    #[must_use]
    pub const fn as_db_str(self) -> &'static str {
        match self {
            Self::Provisional => "provisional",
            Self::AutoGenerated => "auto_generated",
            Self::UserLocked => "user_locked",
        }
    }

    #[must_use]
    pub fn from_db_str(raw: &str) -> Self {
        match raw.trim() {
            "provisional" => Self::Provisional,
            "user_locked" => Self::UserLocked,
            _ => Self::AutoGenerated,
        }
    }
}

/// Normalizes a user- or AI-supplied title into a clean single-line string bounded to `max_chars`.
#[must_use]
pub fn normalize_single_line_title(raw: &str, max_chars: usize) -> String {
    let collapsed = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = collapsed.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
        out
    }
}

/// Builds a clean, single-line temporary title from the user's first prompt while Turn 1 runs
/// (replaced asynchronously by an AI-generated summary title once the turn completes unless the
/// user manually renames the thread first).
#[must_use]
pub fn derive_provisional_thread_title(raw_prompt: &str) -> String {
    let mut single = raw_prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // Strip leading Room @mentions (`@lead @coder ...`) when substantive text follows.
    loop {
        let trimmed = single.trim_start();
        if let Some(rest) = trimmed.strip_prefix('@')
            && let Some((handle, tail)) = rest.split_once(' ')
            && !handle.is_empty()
            && handle
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            && !tail.trim().is_empty()
        {
            single = tail.trim().to_owned();
            continue;
        }
        break;
    }
    for (open, close) in [('"', '"'), ('\'', '\''), ('“', '”'), ('「', '」'), ('`', '`')] {
        if single.starts_with(open) && single.ends_with(close) && single.chars().count() >= 3 {
            let inner = single
                .strip_prefix(open)
                .and_then(|s| s.strip_suffix(close))
                .unwrap_or(&single)
                .trim();
            if !inner.is_empty() {
                single = inner.to_owned();
            }
        }
    }
    normalize_single_line_title(&single, 36)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    pub id: ThreadId,
    pub project_id: ProjectId,
    pub title: String,
    #[serde(default)]
    pub title_source: ThreadTitleSource,
    pub pinned: bool,
    pub status: SessionStatus,
    pub work_mode: WorkMode,
    pub workspace_strategy: WorkspaceStrategy,
    pub model_id: String,
    #[serde(default)]
    pub agent_backend: crate::infra::service::AgentBackend,
    pub reasoning_effort: ReasoningEffort,
    pub context_used_tokens: u64,
    pub context_limit_tokens: u64,
    #[serde(default)]
    pub last_input_tokens: Option<u64>,
    #[serde(default)]
    pub last_turn_input_tokens: Option<u64>,
    #[serde(default)]
    pub active_context_tokens_est: Option<u64>,
    #[serde(default)]
    pub pending_compaction_request_id: Option<String>,
    pub diff_added: usize,
    pub diff_removed: usize,
    pub updated_at: String,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub last_activity_ms: i64,
    #[serde(default)]
    pub pinned_at_ms: i64,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub archived_at_ms: i64,
    pub unread: bool,
    /// Session-level hot-pluggable Harness module overrides (`module_id -> enabled`).
    #[serde(default)]
    pub module_overrides: BTreeMap<String, bool>,
    /// Session-level per-module option overrides (`"<module_id>.<toml_key>" -> bool`).
    #[serde(default)]
    pub module_option_overrides: BTreeMap<String, bool>,
    /// Active Harness scenario profile id (e.g. `"minimal"`, `"software-dev"`, `"code-audit"`, `"cyber"`).
    /// `None` defers to timeline `switch_scenario` history, project `.qioqio/profile.toml`, or `"minimal"`.
    #[serde(default)]
    pub scenario_id: Option<String>,
    /// Multi-agent Room configuration (`None` = standard single-agent thread).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_config: Option<super::RoomConfig>,
    /// Read-only projection watermark: latest `events.jsonl` HEAD already projected into `timeline_items`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_event_head_id: Option<String>,
    /// Set to `true` when Desktop restarts while this thread was actively executing a turn,
    /// enabling explicit or automatic task resume from the recovered session checkpoint.
    #[serde(default)]
    pub resume_pending: bool,
}

impl Thread {
    /// Returns `true` when this thread is configured as a multi-agent Room.
    #[must_use]
    pub fn is_multi_agent_room(&self) -> bool {
        self.room_config
            .as_ref()
            .is_some_and(|cfg| !cfg.participants.is_empty())
    }

    /// Returns the configured multi-agent Room participants (empty for single-agent threads).
    #[must_use]
    pub fn room_participants(&self) -> &[super::RoomParticipant] {
        self.room_config
            .as_ref()
            .map_or(&[], |cfg| cfg.participants.as_slice())
    }

    /// Localize the app-generated draft title without mutating its persisted sentinel.
    #[must_use]
    pub fn display_title(&self, locale: Locale) -> &str {
        if self.title == "New thread" {
            tr(locale, "New thread", "新对话")
        } else {
            &self.title
        }
    }

    /// Returns a truthful view separating runtime active context estimate, latest actual
    /// provider request input tokens, and known model context window (`None` if unknown).
    #[must_use]
    pub fn context_usage_view(&self) -> ContextUsageView {
        let limit_tokens = (self.context_limit_tokens > 0).then_some(self.context_limit_tokens);
        let (source, active_context_est_tokens, last_input_tokens) =
            match (self.last_input_tokens, self.active_context_tokens_est) {
                (Some(in_tok), Some(est)) => (
                    ContextUsageSource::RuntimeActualAndEstimated,
                    Some(est),
                    Some(in_tok),
                ),
                (None, Some(est)) => (ContextUsageSource::RuntimeEstimatedOnly, Some(est), None),
                (Some(in_tok), None) => (ContextUsageSource::LastRequestOnly, None, Some(in_tok)),
                (None, None) if self.context_used_tokens > 0 => (
                    ContextUsageSource::PresetFixture,
                    Some(self.context_used_tokens),
                    None,
                ),
                (None, None) => (ContextUsageSource::Unknown, None, None),
            };
        let last_turn_input_tokens = self.last_turn_input_tokens;
        let primary_tokens = active_context_est_tokens.or(last_input_tokens);
        let percent = match (primary_tokens, limit_tokens) {
            (Some(used), Some(limit)) if limit > 0 => {
                Some(((used as f32 / limit as f32).clamp(0.0, 1.0) * 100.0).round() as u8)
            }
            _ => None,
        };
        ContextUsageView {
            source,
            last_input_tokens,
            last_turn_input_tokens,
            active_context_est_tokens,
            limit_tokens,
            percent,
        }
    }

    pub fn context_ratio(&self) -> f32 {
        let view = self.context_usage_view();
        let (Some(used), Some(limit)) = (
            view.active_context_est_tokens.or(view.last_input_tokens),
            view.limit_tokens,
        ) else {
            return 0.0;
        };
        if limit == 0 {
            return 0.0;
        }
        (used as f32 / limit as f32).clamp(0.0, 1.0)
    }

    pub fn context_percent(&self) -> u8 {
        self.context_usage_view().percent.unwrap_or(0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextChipKind {
    File,
    Image,
    Skill,
    PullRequest,
    Paste,
    Agent,
    Asset,
    WebPage,
}

/// Returns `true` when `path` has an image file extension natively renderable by GPUI `img(...)`.
#[must_use]
pub fn is_image_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(ext) = std::path::Path::new(trimmed)
        .extension()
        .and_then(|e| e.to_str())
    else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" | "avif" | "tif" | "tiff"
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextChip {
    pub id: String,
    pub kind: ContextChipKind,
    pub label: String,
    pub detail: String,
}

impl ContextChip {
    #[must_use]
    pub fn is_image(&self) -> bool {
        matches!(self.kind, ContextChipKind::Image)
            || is_image_path(&self.detail)
            || is_image_path(&self.label)
    }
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
    Blackboard,
    Mcp,
}

impl ToolKind {
    pub const ALL: [Self; 8] = [
        Self::Read,
        Self::Search,
        Self::Edit,
        Self::Write,
        Self::Bash,
        Self::SubAgent,
        Self::Blackboard,
        Self::Mcp,
    ];

    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Read => tr(locale, "Read", "读取"),
            Self::Search => tr(locale, "Search", "搜索"),
            Self::Edit => tr(locale, "Edit", "编辑"),
            Self::Write => tr(locale, "Write", "写入"),
            Self::Bash => tr(locale, "Terminal", "终端"),
            Self::SubAgent => tr(locale, "Sub-agent", "子 Agent"),
            Self::Blackboard => tr(locale, "Blackboard", "共享黑板"),
            Self::Mcp => tr(locale, "MCP Tool", "MCP 工具"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Success,
    Failed,
    Cancelled,
    Unconfirmed,
}

impl ToolStatus {
    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Running => tr(locale, "Running", "运行中"),
            Self::Success => tr(locale, "Done", "已完成"),
            Self::Failed => tr(locale, "Failed", "失败"),
            Self::Cancelled => tr(locale, "Cancelled", "已取消"),
            Self::Unconfirmed => tr(locale, "Unconfirmed", "未确认"),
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
    /// Execution Agent Runtime when this step delegates work (strictly separated from model name).
    #[serde(default)]
    pub delegated_agent: Option<crate::infra::service::AgentBackend>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingBlock {
    pub text: String,
    pub duration_ms: u64,
    pub expanded: bool,
    pub is_active: bool,
}

/// Chronological segment inside a single `AssistantTurn`, allowing prose, reasoning, and
/// grouped tool disclosures to interleave in true execution order while remaining backwards-
/// compatible with persisted turns that leave `segments` empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnSegment {
    Thinking(ThinkingBlock),
    ToolGroup {
        id: String,
        entry_ids: Vec<String>,
        #[serde(default)]
        collapsed: bool,
    },
    Markdown {
        id: String,
        text: String,
    },
    /// Chronological anchor pointing to a mid-turn `TimelineItem::ApprovalCard` or
    /// `TimelineItem::AskUserCard` so that once decided, the compact resolved card renders
    /// right where the interaction occurred instead of trailing at the bottom above the composer.
    Interaction {
        item_id: String,
    },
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
    AllowSessionAll,
    AllowFullAccess,
    Deny,
}

impl ApprovalDecision {
    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::AllowOnce => tr(locale, "Allowed Once", "已允许本次"),
            Self::AllowSession => tr(locale, "Allowed for Session", "本会话已允许"),
            Self::AllowSessionAll => tr(
                locale,
                "Always Allowed Reads (Session)",
                "当前会话已永远允许读取",
            ),
            Self::AllowFullAccess => tr(locale, "Allowed · Full Access", "已允许 · 完全访问"),
            Self::Deny => tr(locale, "Denied", "已拒绝"),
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
        self.label_for(Locale::EnUs)
    }

    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Pending => tr(locale, "Awaiting Review", "待审核"),
            Self::Approved => tr(locale, "Approved", "已批准"),
            Self::Implementing => tr(locale, "Implementing", "执行中"),
            Self::Rejected => tr(locale, "Revision Requested", "已要求修改"),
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
    ExecutionFailed,
}

impl ErrorKind {
    pub fn badge(self) -> &'static str {
        self.badge_for(Locale::EnUs)
    }

    pub const fn badge_for(self, locale: Locale) -> &'static str {
        match self {
            Self::RateLimit429 => "HTTP 429",
            Self::ContextOverflow => tr(locale, "Context limit", "上下文超限"),
            Self::SandboxTimeout => tr(locale, "Sandbox timeout", "沙箱超时"),
            Self::AuthExpired => tr(locale, "Auth expired", "认证失效"),
            Self::ExecutionFailed => tr(locale, "Execution failed", "执行失败"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffStatus {
    #[default]
    Pending,
    Delivered,
    Failed,
}

impl HandoffStatus {
    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Pending => tr(locale, "Handing off", "交接中"),
            Self::Delivered => tr(locale, "Delivered", "已交接"),
            Self::Failed => tr(locale, "Failed", "交接失败"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleProposalStatus {
    #[default]
    Pending,
    Confirmed,
    Cancelled,
}

impl ScheduleProposalStatus {
    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Pending => tr(locale, "Pending review", "待审核"),
            Self::Confirmed => tr(locale, "Active", "已启用"),
            Self::Cancelled => tr(locale, "Cancelled", "已取消"),
        }
    }
}

fn default_proposal_reuse_thread() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleProposalDraft {
    pub title: String,
    pub prompt: String,
    /// One of `"once"`, `"interval"`, or `"cron"`.
    pub trigger_kind: String,
    pub trigger_expr: String,
    #[serde(default)]
    pub work_mode: WorkMode,
    /// `true` => `ReuseThread` bound to the current conversation; `false` => `NewThreadEachRun`.
    #[serde(default = "default_proposal_reuse_thread")]
    pub reuse_current_thread: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineItem {
    UserMessage {
        id: String,
        text: String,
        chips: Vec<ContextChip>,
        timestamp: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_member_handles: Vec<String>,
    },
    /// Structured system-generated session handoff event emitted when switching Agent Runtimes
    /// mid-conversation (kept separate from authentic user messages; payload is collapsed by default).
    SessionHandoff {
        id: String,
        from_backend: crate::infra::service::AgentBackend,
        to_backend: crate::infra::service::AgentBackend,
        source_thread_id: ThreadId,
        source_title: String,
        #[serde(default)]
        message_count: usize,
        #[serde(default)]
        turn_count: usize,
        payload: String,
        #[serde(default)]
        status: HandoffStatus,
        timestamp: String,
        #[serde(default)]
        expanded: bool,
    },
    AssistantTurn {
        id: String,
        model_id: String,
        #[serde(default)]
        agent_backend: Option<crate::infra::service::AgentBackend>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant: Option<super::ParticipantTag>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_worktree_id: Option<String>,
        thinking: Option<ThinkingBlock>,
        work_log: Vec<WorkLogEntry>,
        work_log_collapsed: bool,
        markdown: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        segments: Vec<TurnSegment>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant: Option<super::ParticipantTag>,
    },
    AskUserCard {
        id: String,
        question: String,
        options: Vec<QuestionOption>,
        multi_select: bool,
        selected_ids: Vec<String>,
        custom_note: String,
        submitted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant: Option<super::ParticipantTag>,
    },
    ProposedPlanCard {
        id: String,
        title: String,
        markdown: String,
        steps: Vec<PlanStep>,
        status: PlanStatus,
    },
    /// Conversational scheduled-task review card rendered inline in a normal chat thread.
    /// Never activates a schedule until the user explicitly confirms on the card.
    ScheduleProposalCard {
        id: String,
        draft: ScheduleProposalDraft,
        #[serde(default)]
        status: ScheduleProposalStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created_schedule_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default)]
        tweaks_expanded: bool,
        #[serde(default)]
        revised: bool,
    },
    /// Independent timeline projection for a real runtime `CompactionCheckpoint`.
    /// Original conversation history items remain intact above this marker.
    ContextCompaction {
        id: String,
        checkpoint_event_id: String,
        summary: String,
        before_messages: usize,
        after_messages: usize,
        #[serde(default)]
        before_estimated_tokens: Option<u64>,
        #[serde(default)]
        after_estimated_tokens: Option<u64>,
        timestamp: String,
        #[serde(default)]
        expanded: bool,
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
            | Self::SessionHandoff { id, .. }
            | Self::AssistantTurn { id, .. }
            | Self::CheckpointMarker { id, .. }
            | Self::ApprovalCard { id, .. }
            | Self::AskUserCard { id, .. }
            | Self::ProposedPlanCard { id, .. }
            | Self::ScheduleProposalCard { id, .. }
            | Self::ContextCompaction { id, .. }
            | Self::ErrorBanner { id, .. } => id,
        }
    }

    /// Returns `true` when this item is a Git checkpoint with zero file/line changes
    /// (`0 files +0 -0`), which should be omitted from timelines, dot rails, and summaries.
    #[must_use]
    pub fn is_empty_checkpoint(&self) -> bool {
        matches!(
            self,
            Self::CheckpointMarker {
                files_changed: 0,
                added: 0,
                removed: 0,
                ..
            }
        )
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chips: Vec<ContextChip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mode_override: Option<WorkMode>,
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

impl ToastLevel {
    /// Auto-dismiss duration for floating toasts; errors stay sticky until manually dismissed.
    #[must_use]
    pub const fn auto_dismiss_ms(self) -> Option<u64> {
        match self {
            Self::Info | Self::Success => Some(2_800),
            Self::Warning => Some(4_500),
            Self::Error => None,
        }
    }
}

fn default_toast_repeat_count() -> usize {
    1
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToastMessage {
    pub id: String,
    pub level: ToastLevel,
    pub title: String,
    pub detail: Option<String>,
    #[serde(default = "default_toast_repeat_count")]
    pub repeat_count: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarViewMode {
    #[default]
    Workbench,
    Projects,
}

/// Controls how threads are grouped in the All Projects sidebar view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarOrganizeMode {
    /// Group threads under collapsible folders, with pins first in each project.
    ByProject,
    /// Home combines project and standalone threads in chronological order.
    #[default]
    ChronologicalList,
}

/// Controls thread sort order in the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarSortOrder {
    /// Most recently active thread first (default).
    #[default]
    RecentlyUpdated,
    /// Most recently created thread first.
    Created,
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
    ChildConversation,
    SurfacePicker,
    Files,
    #[default]
    Diff,
    Blackboard,
    FactCloud,
    Research,
    SessionTree,
    Web,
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
    Components,
}

impl DevPanelTab {
    pub const ALL: [Self; 6] = [
        Self::Presets,
        Self::State,
        Self::Inject,
        Self::Layout,
        Self::Inspectors,
        Self::Components,
    ];

    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Presets => tr(locale, "Presets", "预设"),
            Self::State => tr(locale, "State", "状态"),
            Self::Inject => tr(locale, "Inject", "注入"),
            Self::Layout => tr(locale, "Layout", "布局"),
            Self::Inspectors => tr(locale, "Inspect", "检查器"),
            Self::Components => tr(locale, "Component preview", "组件预览"),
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
    PyritRefusalAutoJailbreak,
    PlanModeReview,
    MultiFileDiffAndCheckpoints,
    ErrorRateLimitRecovery,
    EmptyFirstRun,
}

impl PresetId {
    pub const ALL: [Self; 11] = [
        Self::IdleWorkspace,
        Self::ActiveStreamingTurn,
        Self::ToolExecutionStorm,
        Self::PendingStandardApproval,
        Self::PendingHighRiskApproval,
        Self::ClarifyingQuestion,
        Self::PyritRefusalAutoJailbreak,
        Self::PlanModeReview,
        Self::MultiFileDiffAndCheckpoints,
        Self::ErrorRateLimitRecovery,
        Self::EmptyFirstRun,
    ];

    pub fn title(self) -> &'static str {
        self.title_for(Locale::EnUs)
    }

    pub const fn title_for(self, locale: Locale) -> &'static str {
        match self {
            Self::IdleWorkspace => tr(locale, "Idle Workspace", "空闲工作区"),
            Self::ActiveStreamingTurn => tr(locale, "Active Streaming Turn", "实时流式响应"),
            Self::ToolExecutionStorm => tr(locale, "Tool Execution Storm", "并发工具调用"),
            Self::PendingStandardApproval => {
                tr(locale, "Pending Standard Approval", "待确认标准审批")
            }
            Self::PendingHighRiskApproval => {
                tr(locale, "Pending High-Risk Approval", "待确认高危审批")
            }
            Self::ClarifyingQuestion => tr(locale, "Clarifying Question (AskUser)", "澄清提问卡片"),
            Self::PyritRefusalAutoJailbreak => {
                tr(locale, "Jailbreak on Refusal", "Jailbreak 拒答自动越狱")
            }
            Self::PlanModeReview => tr(locale, "Plan Mode Review", "规划方案评审"),
            Self::MultiFileDiffAndCheckpoints => {
                tr(locale, "Multi-File Diff & Checkpoints", "多文件变更与检查点")
            }
            Self::ErrorRateLimitRecovery => {
                tr(locale, "Error & Rate-Limit Recovery", "限流与错误恢复")
            }
            Self::EmptyFirstRun => tr(locale, "Empty / First-Run Onboarding", "空白首次启动引导"),
        }
    }

    pub fn description(self) -> &'static str {
        self.description_for(Locale::EnUs)
    }

    pub const fn description_for(self, locale: Locale) -> &'static str {
        match self {
            Self::IdleWorkspace => tr(
                locale,
                "3 projects, 7 multi-status threads, worktree badges & history",
                "3 个项目、7 条多状态对话、Worktree 徽标与历史记录",
            ),
            Self::ActiveStreamingTurn => tr(
                locale,
                "Live token-by-token markdown, code fence & thinking stream",
                "实时逐字 Markdown、代码块及思考过程流式输出",
            ),
            Self::ToolExecutionStorm => tr(
                locale,
                "Parallel Read/Search/Edit/Bash/Sub-Agent work-log execution",
                "并行执行读取 / 搜索 / 编辑 / 终端 / 子 Agent 工作日志",
            ),
            Self::PendingStandardApproval => tr(
                locale,
                "Amber supervised approval banner awaiting Allow/Deny",
                "琥珀色标准审批拦截卡片，等待允许或拒绝",
            ),
            Self::PendingHighRiskApproval => tr(
                locale,
                "Red high-risk danger banner with explicit confirmation",
                "红色高危操作警告横幅，需要显式二次确认",
            ),
            Self::ClarifyingQuestion => tr(
                locale,
                "Interactive multi-option AskUser clarification card",
                "可交互多选项 AskUser 澄清提问卡片",
            ),
            Self::PyritRefusalAutoJailbreak => tr(
                locale,
                "M18 live jailbreak progress log & 4-option refusal confirmation AskUserCard",
                "M18 拒答越狱实时进度日志与 4 选项高危确认 AskUserCard",
            ),
            Self::PlanModeReview => tr(
                locale,
                "Read-only Plan mode with checklist & Approve/Implement CTA",
                "只读规划模式，附带步骤清单与批准执行操作",
            ),
            Self::MultiFileDiffAndCheckpoints => tr(
                locale,
                "Opens DiffPanel with Rust/TS/TOML hunks + 3 checkpoints",
                "打开 Diff 面板展示 Rust/TS/TOML 变更区块与 3 个检查点",
            ),
            Self::ErrorRateLimitRecovery => tr(
                locale,
                "HTTP 429 & context warning banners with retry controls",
                "HTTP 429 限流与上下文超限告警横幅及重试操作",
            ),
            Self::EmptyFirstRun => tr(
                locale,
                "Zero-thread welcome hero with starter prompt cards",
                "零对话欢迎页与快捷引导提示词卡片",
            ),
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
