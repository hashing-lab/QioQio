use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Local, Utc};
use gpui_kit::Context;
use uuid::Uuid;

use crate::domain::*;
use crate::i18n::{LanguagePreference, Locale, UiText, t, tr};
use crate::infra::config::{
    CODE_FONT_SIZE_MAX, CODE_FONT_SIZE_MIN, DesktopConfig, RemoteDaemonProfile, UI_FONT_SIZE_MAX,
    UI_FONT_SIZE_MIN, WindowCloseBehavior,
};
use crate::infra::db::{DbStats, DesktopDb};
use crate::theme::{CodeThemePreference, UiFontMode, UiFontRole, UiTypographySettings};
use crate::infra::env_check::{
    DetectedCredentialKind, DetectedLocalCredential, EnvCheckReport, EnvFixAction,
    run_env_self_check_blocking, run_migrate_legacy_credentials_blocking,
    run_npm_global_install_blocking, scan_local_compliant_credentials,
};
use crate::infra::git::{
    GitWorktreeInfo, WorkspaceGitSnapshot, compute_canonical_worktree_path, detect_git_branch,
    git_changed_files_since_ref, git_checkout_branch, git_clone_repo, git_commit_staged,
    git_create_and_checkout_branch, git_create_checkpoint, git_init_new_project,
    git_list_branches, git_list_worktrees, git_main_worktree_root, git_push_and_smart_pr,
    git_recent_commits, git_restore_checkpoint, git_stage_file, git_stage_hunk, git_worktree_add,
    git_worktree_merge_into_base, git_worktree_remove, inspect_workspace_git, list_workspace_files,
    paths_refer_to_same_dir, resolve_existing_dir, shorten_display_path, validate_git_branch_name,
};
use crate::infra::http_client::{
    AgentHttpClient, CreateGatewayProviderRequest, ExtensionPairSession,
    GatewayCapabilitiesSummary, GatewayCapabilityApproval, GatewayProviderSummary, MockHttpMode,
    ProbeResponse, UpdateGatewayProviderRequest,
};
use crate::infra::logging::TracingRingBuffer;
use crate::infra::service::{
    AcpBackendStatus, AgentBackend, LocalSkillInfo, discover_local_skills, probe_local_acp_backends,
};
use crate::infra::syntax::SyntaxHighlighter;
use crate::infra::terminal::{
    EmbeddedTerminal, PtyStatus, TerminalSelection, default_shell_name, resolve_terminal_cwd,
};
use crate::infra::version_consistency::{
    RuntimeConsistencyReport, probe_runtime_consistency_blocking,
    rebuild_workspace_packages_blocking, relaunch_desktop_executable_blocking,
    relaunch_local_qioqiod_blocking,
};
use crate::state::harness_bridge::{HarnessSessionBridge, HarnessUiDelta};
use crate::state::live_turn::{
    AcpConfigChoice, AcpDynamicConfigOption, BlackboardEntrySummary, CompactionInvokeError,
    HarnessCompactOutcome, HarnessDoctorSnapshot, LiveTurnEvent, LiveTurnHandle, LiveTurnRequest,
    SessionEventSummary, find_qioqio_harness_bin,
    load_thread_session_events, load_workspace_blackboard_entries, read_session_lineage_projection,
    rollback_thread_session_to, run_harness_compact_blocking, run_harness_doctor_blocking,
    spawn_live_harness_turn,
};
use crate::state::mock_engine::{MockStreamDelta, spawn_mock_turn_stream};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileTreeSearchMode {
    #[default]
    Name,
    Content,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProviderModalTab {
    #[default]
    ApiKey,
    LocalServer,
    OAuth,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteConfirmTarget {
    Provider { id: String, name: String },
    Subscription { id: String, label: String },
    Project { id: ProjectId, name: String, thread_count: usize },
    ResetConfig,
    RestoreProxy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingOAuthFlow {
    pub account_id: String,
    pub adapter_id: String,
    pub label: String,
    pub auth_method: String,
    pub authorize_url: Option<String>,
    pub verification_uri: Option<String>,
    pub user_code: Option<String>,
    pub state: String,
    pub busy: bool,
    pub error: Option<String>,
}

/// Per-turn in-memory wall-clock timer and raw thinking buffer for live streaming turns.
/// Tracks real thinking and turn latencies without requiring SQLite schema changes.
#[derive(Clone, Debug)]
pub(crate) struct ActiveTurnTiming {
    pub started_at: std::time::Instant,
    pub thinking_started_at: Option<std::time::Instant>,
    pub thinking_ended_at: Option<std::time::Instant>,
    pub raw_thinking_buf: String,
}

impl ActiveTurnTiming {
    pub(crate) fn start_now() -> Self {
        Self {
            started_at: std::time::Instant::now(),
            thinking_started_at: None,
            thinking_ended_at: None,
            raw_thinking_buf: String::new(),
        }
    }

    pub(crate) fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    pub(crate) fn mark_thinking_started(&mut self) {
        if self.thinking_started_at.is_none() {
            self.thinking_started_at = Some(std::time::Instant::now());
        }
    }

    pub(crate) fn finish_thinking_ms(&mut self) -> u64 {
        let end = *self
            .thinking_ended_at
            .get_or_insert_with(std::time::Instant::now);
        self.thinking_started_at
            .map_or(0, |start| end.saturating_duration_since(start).as_millis() as u64)
    }

    /// Finalizes the current thinking burst's wall-clock duration and resets the raw thinking
    /// buffer so any subsequent thinking burst later in the same turn is timed independently.
    pub(crate) fn finish_and_reset_thinking_ms(&mut self) -> u64 {
        let ms = self.finish_thinking_ms();
        self.thinking_started_at = None;
        self.thinking_ended_at = None;
        self.raw_thinking_buf.clear();
        ms
    }
}

/// Merges an incoming `WorkLogEntry` update (`tool_call_delta` -> `tool_call` -> `tool_result`)
/// into an existing entry with the same `call_id` without losing previously captured arguments,
/// targets, diff stats, or user expand state.
pub(crate) fn merge_work_log_entry(existing: &mut WorkLogEntry, incoming: WorkLogEntry) {
    // Upgrade generic/default kind when incoming carries a richer target or specific kind.
    if !incoming.target.trim().is_empty() {
        existing.target = incoming.target;
        existing.kind = incoming.kind;
    } else if existing.target.trim().is_empty() && incoming.kind != ToolKind::Mcp {
        existing.kind = incoming.kind;
    }
    if !incoming.title.trim().is_empty()
        && (existing.title.trim().is_empty()
            || incoming.status == ToolStatus::Running
            || existing.title.eq_ignore_ascii_case("acp_tool")
            || existing.title.eq_ignore_ascii_case("tool"))
    {
        existing.title = incoming.title;
    }
    existing.status = incoming.status;
    if incoming.duration_ms > 0 {
        existing.duration_ms = incoming.duration_ms;
    }
    if !incoming.summary.trim().is_empty() {
        existing.summary = incoming.summary;
    }
    if !incoming.detail_output.trim().is_empty() {
        existing.detail_output = incoming.detail_output;
    }
    if incoming.diff_stats.is_some() {
        existing.diff_stats = incoming.diff_stats;
    }
    if incoming.delegated_agent.is_some() {
        existing.delegated_agent = incoming.delegated_agent;
    }
}

pub(crate) fn upsert_thinking_segment(
    segments: &mut Vec<TurnSegment>,
    cleaned_text: String,
    duration_ms: u64,
) {
    if let Some(TurnSegment::Thinking(tb)) = segments.last_mut()
        && tb.is_active
    {
        tb.text = cleaned_text;
        tb.duration_ms = duration_ms;
        return;
    }
    segments.push(TurnSegment::Thinking(ThinkingBlock {
        text: cleaned_text,
        duration_ms,
        expanded: true,
        is_active: true,
    }));
}

pub(crate) fn collapse_active_thinking(
    thinking: &mut Option<ThinkingBlock>,
    segments: &mut [TurnSegment],
    duration_override_ms: Option<u64>,
) {
    if let Some(tb) = thinking.as_mut()
        && tb.is_active
    {
        tb.is_active = false;
        tb.expanded = false;
        if let Some(ms) = duration_override_ms.filter(|&m| m > 0) {
            tb.duration_ms = ms;
        }
    }
    for seg in segments.iter_mut() {
        if let TurnSegment::Thinking(tb) = seg
            && tb.is_active
        {
            tb.is_active = false;
            tb.expanded = false;
            if let Some(ms) = duration_override_ms.filter(|&m| m > 0) {
                tb.duration_ms = ms;
            }
        }
    }
}

pub(crate) fn upsert_work_log_and_segment(
    work_log: &mut Vec<WorkLogEntry>,
    segments: &mut Vec<TurnSegment>,
    entry: WorkLogEntry,
) {
    let entry_id = entry.id.clone();
    if let Some(existing) = work_log.iter_mut().find(|e| e.id == entry_id) {
        merge_work_log_entry(existing, entry);
    } else {
        work_log.push(entry);
    }
    let already_grouped = segments.iter().any(|seg| {
        matches!(seg, TurnSegment::ToolGroup { entry_ids, .. } if entry_ids.iter().any(|id| id == &entry_id))
    });
    if !already_grouped {
        if let Some(TurnSegment::ToolGroup { entry_ids, .. }) = segments.last_mut() {
            entry_ids.push(entry_id);
        } else {
            let group_id = format!("grp-{}", segments.len());
            segments.push(TurnSegment::ToolGroup {
                id: group_id,
                entry_ids: vec![entry_id],
                collapsed: false,
            });
        }
    }
}

pub(crate) fn append_markdown_segment(segments: &mut Vec<TurnSegment>, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    if let Some(TurnSegment::Markdown { text, .. }) = segments.last_mut() {
        text.push_str(chunk);
    } else {
        let seg_id = format!("md-{}", segments.len());
        segments.push(TurnSegment::Markdown {
            id: seg_id,
            text: chunk.to_owned(),
        });
    }
}

pub(crate) fn collapse_finished_tool_groups(
    work_log: &[WorkLogEntry],
    work_log_collapsed: &mut bool,
    segments: &mut [TurnSegment],
) {
    if !work_log.is_empty() && work_log.iter().all(|e| e.status != ToolStatus::Running) {
        *work_log_collapsed = true;
    }
    for seg in segments.iter_mut() {
        if let TurnSegment::ToolGroup {
            entry_ids,
            collapsed,
            ..
        } = seg
        {
            let all_done = entry_ids.iter().all(|eid| {
                work_log
                    .iter()
                    .find(|e| e.id == *eid)
                    .is_none_or(|e| e.status != ToolStatus::Running)
            });
            if all_done {
                *collapsed = true;
            }
        }
    }
}

pub(crate) fn finalize_turn_segments(
    thinking: &mut Option<ThinkingBlock>,
    work_log: &mut [WorkLogEntry],
    work_log_collapsed: &mut bool,
    segments: &mut Vec<TurnSegment>,
) {
    if let Some(tb) = thinking.as_mut() {
        let cleaned = sanitize_thinking_text(&tb.text).to_owned();
        if cleaned.is_empty() {
            *thinking = None;
        } else {
            tb.text = cleaned;
            if tb.is_active {
                tb.is_active = false;
                tb.expanded = false;
            }
        }
    }
    for entry in work_log.iter_mut() {
        if entry.status == ToolStatus::Running {
            entry.status = ToolStatus::Success;
        }
    }
    if !work_log.is_empty() {
        *work_log_collapsed = true;
    }
    segments.retain_mut(|seg| match seg {
        TurnSegment::Thinking(tb) => {
            let cleaned = sanitize_thinking_text(&tb.text).to_owned();
            if cleaned.is_empty() {
                false
            } else {
                tb.text = cleaned;
                if tb.is_active {
                    tb.is_active = false;
                    tb.expanded = false;
                }
                true
            }
        }
        TurnSegment::ToolGroup { collapsed, .. } => {
            *collapsed = true;
            true
        }
        TurnSegment::Markdown { text, .. } => !text.is_empty(),
    });
}

const THINKING_HEARTBEAT_PREFIXES: &[&str] = &[
    "正在思考...",
    "正在思考…",
    "思考中...",
    "思考中…",
    "Thinking...",
    "Thinking…",
];

/// Strips transient status-heartbeat prefixes emitted by ACP adapters (such as ZCode's
/// `"正在思考..."`) from reasoning text while preserving genuine reasoning content verbatim.
#[must_use]
pub fn sanitize_thinking_text(raw: &str) -> &str {
    let mut cur = raw.trim_start();
    loop {
        let mut stripped = false;
        for prefix in THINKING_HEARTBEAT_PREFIXES {
            if let Some(rest) = cur.strip_prefix(prefix) {
                cur = rest.trim_start();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    cur
}

pub(crate) fn is_partial_thinking_heartbeat(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && THINKING_HEARTBEAT_PREFIXES
            .iter()
            .any(|prefix| prefix.starts_with(trimmed))
}

pub(crate) fn local_hhmm_now() -> String {
    Local::now().format("%H:%M").to_string()
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DeferredDaemonStatus {
    pub active_context_tokens_est: Option<u64>,
    pub last_input_tokens: Option<u64>,
    pub last_turn_input_tokens: Option<u64>,
    pub context_limit_tokens: Option<u64>,
}

/// Staged initial attach sync (`Welcome` snapshot + catch-up `EventDelta` compaction records)
/// committed atomically once `InitialSyncComplete` arrives, preventing cold-start `Welcome`
/// usage metrics from persisting to SQLite ahead of a failing `ContextCompaction` card insert.
#[derive(Clone, Debug, Default)]
pub(crate) struct PendingInitialDaemonSync {
    pub status: DeferredDaemonStatus,
    pub staged_compactions: Vec<TimelineItem>,
    pub matched_request_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactionSupport {
    Supported,
    Unsupported,
    ProbeFailed,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionCompactionCapability {
    pub support: CompactionSupport,
    pub reason: String,
    pub can_run_now: bool,
    pub blocked_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAgentSwitch {
    pub from_backend: AgentBackend,
    pub to_backend: AgentBackend,
    pub source_thread_id: ThreadId,
    pub source_title: String,
    pub message_count: usize,
    pub turn_count: usize,
    pub preview_summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoChangedFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingUndoConfirm {
    pub thread_id: String,
    pub msg_id: String,
    pub prompt_preview: String,
    pub attachment_count: usize,
    pub checkpoint_turn: Option<usize>,
    pub checkpoint_git_ref: Option<String>,
    pub changed_files: Vec<UndoChangedFile>,
    pub revert_files: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RevertedPrompt {
    pub text: String,
    pub chips: Vec<ContextChip>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerPopupKind {
    MentionFile,
    Skill,
    SlashCommand,
    PullRequest,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrimaryMode {
    #[default]
    Workspace,
    Resources,
    Integrations,
    Settings,
    CallTrace,
}

impl PrimaryMode {
    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Workspace => t(locale, UiText::ModeWorkspace),
            Self::Resources => t(locale, UiText::ModeResources),
            Self::Integrations => t(locale, UiText::ModeIntegrations),
            Self::Settings => t(locale, UiText::ModeSettings),
            Self::CallTrace => crate::i18n::tr(locale, "Call Trace", "调用轨迹"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResourcesTab {
    #[default]
    Providers,
    Routing,
    Usage,
}

impl ResourcesTab {
    pub const ALL: [Self; 3] = [Self::Providers, Self::Routing, Self::Usage];

    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Providers => t(locale, UiText::TabProviders),
            Self::Routing => t(locale, UiText::TabModelsRouting),
            Self::Usage => t(locale, UiText::TabUsageCost),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IntegrationsTab {
    #[default]
    Agents,
    Capabilities,
    Browser,
    Endpoints,
}

impl IntegrationsTab {
    pub const ALL: [Self; 4] = [
        Self::Agents,
        Self::Capabilities,
        Self::Browser,
        Self::Endpoints,
    ];

    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub fn label_for(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::Agents, _) => t(locale, UiText::TabExternalAgents),
            (Self::Capabilities, _) => t(locale, UiText::TabSkillsMcp),
            (Self::Browser, Locale::ZhCn) => "浏览器",
            (Self::Browser, Locale::EnUs) => "Browser",
            (Self::Endpoints, Locale::ZhCn) => "端点",
            (Self::Endpoints, Locale::EnUs) => "Endpoints",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    General,
    ModelProviders,
    Extensions,
    Environment,
    Modules,
    Appearance,
    Models,
    Gateway,
    GitWorktrees,
    StorageToml,
    About,
}

impl SettingsTab {
    pub const ALL: [Self; 10] = [
        Self::General,
        Self::ModelProviders,
        Self::Extensions,
        Self::Modules,
        Self::Environment,
        Self::Gateway,
        Self::Models,
        Self::GitWorktrees,
        Self::StorageToml,
        Self::About,
    ];

    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub fn label_for(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::General | Self::Appearance, _) => t(locale, UiText::TabGeneral),
            (Self::ModelProviders, _) => t(locale, UiText::SidebarNavProviders),
            (Self::Extensions, _) => t(locale, UiText::SidebarNavAgents),
            (Self::Environment, _) => t(locale, UiText::TabEnvironment),
            (Self::Modules, Locale::ZhCn) => "模块",
            (Self::Modules, Locale::EnUs) => "Modules",
            (Self::Gateway, Locale::ZhCn) => "安全",
            (Self::Gateway, Locale::EnUs) => "Security",
            (Self::Models, Locale::ZhCn) => "网络",
            (Self::Models, Locale::EnUs) => "Network",
            (Self::GitWorktrees, Locale::ZhCn) => "工作区",
            (Self::GitWorktrees, Locale::EnUs) => "Workspace",
            (Self::StorageToml, Locale::ZhCn) => "高级",
            (Self::StorageToml, Locale::EnUs) => "Advanced",
            (Self::About, Locale::ZhCn) => "关于",
            (Self::About, Locale::EnUs) => "About",
        }
    }
}

/// Snapshot of workspace/UI state captured before navigating to a secondary page
/// (`Resources`, `Integrations`, `Settings`), enabling faithful Back navigation without
/// cancelling active runs or losing drafts, model filters, or scroll positions.
#[derive(Clone, Debug, PartialEq)]
pub struct NavSnapshot {
    pub primary_mode: PrimaryMode,
    pub resources_tab: ResourcesTab,
    pub integrations_tab: IntegrationsTab,
    pub settings_tab: SettingsTab,
    pub active_thread_id: Option<ThreadId>,
    pub timeline_scroll_offset_y: f32,
    pub restore_model_picker: bool,
    pub model_picker_provider: Option<String>,
    pub model_picker_query: String,
}

/// Supported reasoning effort levels for a concrete `(AgentBackend, model_id, acp_options)` pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReasoningEffortSupport {
    pub levels: Vec<ReasoningEffort>,
    pub default: ReasoningEffort,
}

/// Computes supported reasoning effort levels strictly from actual ACP `configOptions` or real
/// Native model family capabilities (`None` = the model/runtime does not expose thinking effort).
#[must_use]
pub fn supported_reasoning_efforts(
    backend: AgentBackend,
    model_id: &str,
    acp_options: &[AcpDynamicConfigOption],
) -> Option<ReasoningEffortSupport> {
    if backend != AgentBackend::Native {
        let opt = acp_options.iter().find(|o| {
            o.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("thought_level"))
                || {
                    let id = o.id.to_ascii_lowercase();
                    id.contains("effort") || id.contains("reasoning") || id.contains("thinking")
                }
        })?;
        let mut levels = Vec::new();
        for ch in &opt.choices {
            let v = ch.value.trim().to_ascii_lowercase();
            let mapped = if v == "low" || v.contains("low") {
                Some(ReasoningEffort::Low)
            } else if v == "medium" || v.contains("med") {
                Some(ReasoningEffort::Medium)
            } else if v == "max" || v == "xhigh" || v.contains("max") || v.contains("extra") {
                Some(ReasoningEffort::Max)
            } else if v == "high" || v.contains("high") {
                Some(ReasoningEffort::High)
            } else {
                None
            };
            if let Some(m) = mapped
                && !levels.contains(&m)
            {
                levels.push(m);
            }
        }
        if levels.is_empty() {
            return None;
        }
        let default = opt
            .current_value
            .as_deref()
            .and_then(|raw| {
                let v = raw.trim().to_ascii_lowercase();
                if v.contains("low") {
                    Some(ReasoningEffort::Low)
                } else if v.contains("med") {
                    Some(ReasoningEffort::Medium)
                } else if v.contains("max") || v.contains("xhigh") {
                    Some(ReasoningEffort::Max)
                } else if v.contains("high") {
                    Some(ReasoningEffort::High)
                } else {
                    None
                }
            })
            .filter(|d| levels.contains(d))
            .unwrap_or_else(|| {
                if levels.contains(&ReasoningEffort::High) {
                    ReasoningEffort::High
                } else {
                    levels[0]
                }
            });
        return Some(ReasoningEffortSupport { levels, default });
    }

    let s = model_id.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if s.contains("haiku")
        || s == "openrouter/free"
        || s.contains("deepseek-chat")
        || s.contains("gpt-4o")
        || s.contains("gpt-4.1")
        || s.contains("qwen")
        || s.contains("llama")
        || s.contains("mistral")
    {
        return None;
    }
    if s.contains("claude-sonnet-4")
        || s.contains("claude-opus-4")
        || s.contains("claude-3-7")
        || s.contains("sonnet")
        || s.contains("opus")
        || s.contains("gpt-5")
        || s.contains("codex")
        || s.starts_with("o1")
        || s.starts_with("o3")
        || s.starts_with("o4")
        || s.contains("/o1")
        || s.contains("/o3")
        || s.contains("/o4")
    {
        return Some(ReasoningEffortSupport {
            levels: vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::Max,
            ],
            default: ReasoningEffort::High,
        });
    }
    if s.contains("gemini-2.5") || s.contains("gemini-3") {
        return Some(ReasoningEffortSupport {
            levels: vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ],
            default: ReasoningEffort::Medium,
        });
    }
    if s.contains("glm-5") || s.contains("glm-4.5") || s.contains("thinking") {
        return Some(ReasoningEffortSupport {
            levels: vec![ReasoningEffort::Low, ReasoningEffort::High],
            default: ReasoningEffort::High,
        });
    }
    if s.contains("deepseek-r1") || s.contains("deepseek-reasoner") {
        return Some(ReasoningEffortSupport {
            levels: vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ],
            default: ReasoningEffort::High,
        });
    }
    None
}

impl Drop for DesktopStore {
    fn drop(&mut self) {
        for term in &mut self.terminals {
            term.stop_pty();
        }
    }
}

/// Active attachment preview lightbox target (from pending composer chips or sent timeline bubbles).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentPreviewTarget {
    pub chip: ContextChip,
    pub removable_composer_chip_id: Option<String>,
}

/// Interactive state for the native GPUI `"Create Project"` (`创建项目`) modal.
#[derive(Clone, Debug, Default)]
pub struct NewProjectModalState {
    pub open: bool,
    pub source_location: ExecutionLocationKind,
    pub source_folder: Option<String>,
    pub remote_host: Option<String>,
    pub error: Option<String>,
}

/// Pure, headless-testable desktop application store containing all workspace data,
/// UI layout toggles, mock simulator controls, and infrastructure handles.
pub struct DesktopStore {
    pub runtime: Arc<tokio::runtime::Runtime>,
    pub config: DesktopConfig,
    pub config_path: PathBuf,
    pub db: DesktopDb,
    pub http_client: AgentHttpClient,
    pub logs: TracingRingBuffer,
    pub highlighter: SyntaxHighlighter,

    // Workspace data
    pub projects: Vec<Project>,
    pub threads: Vec<Thread>,
    pub active_thread_id: Option<ThreadId>,
    pub timelines: HashMap<ThreadId, Vec<TimelineItem>>,
    pub diffs: HashMap<ThreadId, Vec<DiffFile>>,
    pub queued_messages: HashMap<ThreadId, Vec<QueuedMessage>>,
    pub thread_tasks: HashMap<ThreadId, Vec<ThreadTaskItem>>,
    pub thread_milestones: HashMap<ThreadId, Vec<ThreadMilestone>>,
    pub scheduled_tasks: Vec<ScheduledTask>,
    pub schedule_recent_runs: Vec<ScheduleRunRecord>,
    pub summary_expand: SummaryPanelExpandState,
    pub summary_prev_mode: SummaryPanelMode,
    pub summary_anim_generation: u64,
    pub schedule_modal_open: bool,
    pub schedule_draft: ScheduleDraftState,
    pub desktop_client_id: String,
    pub composer_chips: Vec<ContextChip>,
    // Text is synced from the textarea; only the active draft's chips are exposed to composer actions.
    composer_draft_text: HashMap<Option<ThreadId>, String>,
    inactive_composer_chips: HashMap<Option<ThreadId>, Vec<ContextChip>>,

    // Terminal drawer tabs (real alacritty_terminal + rightkit-pty instances)
    pub terminals: Vec<EmbeddedTerminal>,
    pub active_terminal_idx: usize,
    pub terminal_output_seq: u64,
    pub terminal_auto_scroll: bool,
    pub terminal_selection: Option<TerminalSelection>,
    pub terminal_tab_counter: usize,

    // Chrome & Panel state
    pub primary_mode: PrimaryMode,
    pub resources_tab: ResourcesTab,
    pub integrations_tab: IntegrationsTab,
    pub rail_open: bool,
    pub approvals_drawer_open: bool,
    pub sidebar_open: bool,
    pub sidebar_search_open: bool,
    pub dev_mock_mode: bool,
    pub sidebar_view_mode: SidebarViewMode,
    pub sidebar_project_filter: Option<ProjectId>,
    pub expanded_project_lists: std::collections::HashSet<ProjectId>,
    pub pinned_group_open: bool,
    pub recent_group_open: bool,
    pub archived_group_open: bool,
    pub sidebar_search: String,
    pub sidebar_filter: SidebarFilter,
    pub settled_shelf_open: bool,
    pub nav_history: Vec<ThreadId>,
    pub nav_index: usize,
    pub page_nav_stack: Vec<NavSnapshot>,
    pub right_dock_open: bool,
    pub right_dock_tab: RightDockTab,
    pub diff_review_expanded: bool,
    pub blackboard_expanded: bool,
    pub blackboard_ui: BlackboardUiState,
    pub focused_event_id: Option<String>,
    pub dev_panel_tab: DevPanelTab,
    pub terminal_open: bool,
    pub diff_view_mode: DiffViewMode,
    pub diff_scope: DiffScope,
    pub selected_diff_file_id: Option<String>,
    pub focused_timeline_item_id: Option<String>,
    pub active_timeline_dot_idx: Option<usize>,
    pub timeline_scrolled_up: bool,
    pub pending_scroll_to_bottom: bool,
    pub pending_restore_scroll_y: Option<f32>,
    pub model_picker_focus_index: Option<usize>,
    pub command_palette_open: bool,
    pub command_palette_query: String,
    pub command_palette_selected: usize,
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
    pub settings_search_query: String,
    pub modules_scope: ModuleScope,
    pub modules_selected_project_id: Option<ProjectId>,
    pub modules_selected_thread_id: Option<ThreadId>,
    pub modules_filter: ModuleFilter,
    pub modules_only_overridden: bool,
    pub modules_search_query: String,
    pub modules_expanded_id: Option<String>,
    pub modules_active_popover: Option<ModulesPopover>,
    pub modules_popup_target: Option<ModulesPopupTarget>,
    pub modules_popup_only_overridden: bool,
    pub modules_last_profile_sync: Option<Result<PathBuf, String>>,
    /// Cached project-level default scenario ids hydrated from `<project_root>/.qioqio/profile.toml`.
    pub project_default_scenarios: HashMap<ProjectId, String>,
    pub trace_inspector: Option<TraceInspectorState>,
    pub settings_code_preview_lang: &'static str,
    pub git_modal_open: bool,
    pub onboarding_open: bool,
    pub onboarding_agents_expanded: bool,
    pub onboarding_enabled_agents: Vec<String>,
    pub onboarding_import_projects: bool,
    pub model_picker_open: bool,
    pub context_popover_open: bool,
    pub model_picker_query: String,
    pub model_picker_provider: Option<String>,
    pub ui_font_picker_target: Option<UiFontRole>,
    pub ui_font_picker_query: String,
    pub ui_font_picker_focus_index: Option<usize>,
    pub font_inventory_generation: u64,
    pub composer_popup: Option<ComposerPopupKind>,
    pub composer_popup_query: String,
    pub composer_popup_selected: usize,
    pub composer_popup_token_range: Option<std::ops::Range<usize>>,
    pub active_context_menu: Option<crate::ui::context_menu::ActiveContextMenu>,
    pub attachment_preview: Option<AttachmentPreviewTarget>,
    pub provider_search_query: String,
    pub workspace_files: Vec<String>,
    pub file_tree_search: String,
    pub file_tree_search_mode: FileTreeSearchMode,
    pub file_tree_expanded_dirs: std::collections::HashSet<String>,
    pub file_tree_preview_path: Option<String>,
    pub file_tree_preview_content: Option<String>,
    pub diff_filter: String,
    pub local_skills: Vec<LocalSkillInfo>,
    pub git_branches: Vec<String>,
    pub git_worktrees: Vec<GitWorktreeInfo>,
    pub branch_switcher_open: bool,
    pub branch_switcher_query: String,
    pub branch_create_mode: bool,
    pub project_switcher_open: bool,
    pub project_switcher_query: String,
    pub env_switcher_open: bool,
    pub env_ssh_submenu_open: bool,
    pub draft_execution_location: ExecutionLocationKind,
    pub draft_remote_host: Option<String>,
    pub new_project_modal: NewProjectModalState,
    pub worktree_op_in_flight: bool,
    pub recent_git_commits: Vec<(String, String)>,
    pub prompt_history: Vec<String>,
    pub prompt_history_cursor: Option<usize>,
    pub prompt_history_draft: Option<String>,
    /// Per-thread Codex-style ghost next-step suggestion (`Tab` to accept in empty Composer).
    pub composer_next_suggestions: HashMap<ThreadId, ComposerNextSuggestion>,
    pub composer_suggestion_generation: u64,
    pub composer_suggestion_in_flight: HashMap<ThreadId, u64>,
    pub active_agent_backend: AgentBackend,
    /// Per-thread bound execution agent (a live session cannot switch agents mid-thread).
    pub thread_backends: HashMap<ThreadId, AgentBackend>,
    /// Secondary confirmation state when the user requests switching agents inside a non-empty session.
    pub pending_agent_switch: Option<PendingAgentSwitch>,
    /// Secondary confirmation state when the user clicks "Undo to this point" on a user prompt.
    pub pending_undo_confirm: Option<PendingUndoConfirm>,
    pub local_acp_backends: Vec<AcpBackendStatus>,
    /// Dynamically discovered ACP `session/new` `configOptions` keyed by backend.
    pub acp_config_options: HashMap<AgentBackend, Vec<AcpDynamicConfigOption>>,
    /// ACP backends currently being probed asynchronously via `initialize` + `session/new`.
    pub acp_probe_in_flight: std::collections::HashSet<AgentBackend>,
    /// Last ACP live model probe error per backend (cleared on next successful probe).
    pub acp_probe_errors: HashMap<AgentBackend, String>,
    /// Test-only guard preventing background ACP subprocess probes during headless UI tests.
    pub disable_auto_acp_probe: bool,
    pub toasts: Vec<ToastMessage>,

    // Developer Panel & Simulator controls
    pub current_preset: PresetId,
    pub sim_generation: u64,
    pub sim_paused: bool,
    pub dev_inject_tool_kind: ToolKind,
    pub dev_inject_tool_status: ToolStatus,
    pub last_http_probe: Option<ProbeResponse>,
    pub last_http_error: Option<String>,
    pub last_db_stats: DbStats,

    // Live qioqiod runtime connections (optional; mock fallback when None)
    pub active_harness_bridge: Option<HarnessSessionBridge>,
    pub active_live_turn: Option<LiveTurnHandle>,
    pub remote_workspace: crate::state::remote_workspace::RemoteWorkspacePool,
    pub remote_ssh_modal: crate::state::remote_workspace::RemoteSshModalState,
    pub desktop_remote_hub: Option<crate::state::remote_workspace::DesktopRemoteHubHandle>,
    /// In-memory wall-clock timers + raw thinking buffers keyed by active `turn_id`.
    pub(crate) active_turn_timings: HashMap<String, ActiveTurnTiming>,
    pub compaction_in_flight: Option<ThreadId>,
    /// Compaction timeline cards that succeeded in runtime/daemon but failed SQLite persistence.
    /// Held so subsequent standalone `StatusUpdate` / `Welcome` frames cannot persist usage
    /// without atomically committing all paired compaction cards in `commit_thread_and_timeline`.
    pub(crate) unpersisted_compaction_projections: HashMap<ThreadId, Vec<TimelineItem>>,
    /// Staged initial attach sync (`Welcome` + catch-up historical `EventDelta`s) awaiting
    /// `InitialSyncComplete` before atomic SQLite commit.
    pub(crate) pending_initial_daemon_sync: HashMap<ThreadId, PendingInitialDaemonSync>,
    /// Daemon `StatusUpdate` usage snapshots received while compaction is still in-flight for a
    /// thread; flushed only once compaction settles transactionally.
    pub(crate) deferred_daemon_status: HashMap<ThreadId, DeferredDaemonStatus>,
    /// Optional per-store environment overrides forwarded to spawned `qioqio-harness` turns
    /// (e.g. safe zero-unsafe test credential injection without mutating process globals).
    pub live_turn_env_overrides: Vec<(String, String)>,
    pub live_providers: Vec<GatewayProviderSummary>,
    pub live_providers_error: Option<String>,
    pub selected_provider_id: Option<String>,
    pub add_provider_open: bool,
    pub provider_modal_tab: ProviderModalTab,
    pub editing_provider_id: Option<String>,
    pub provider_modal_test_result: Option<Result<String, String>>,
    pub provider_modal_testing: bool,
    pub credential_scan_modal_open: bool,
    pub delete_confirm_modal: Option<DeleteConfirmTarget>,
    pub add_provider_template: usize,
    pub add_provider_protocol: String,
    pub add_provider_error: Option<String>,
    pub add_provider_submitting: bool,
    pub detected_local_credentials: Vec<DetectedLocalCredential>,
    pub scanning_local_credentials: bool,
    pub importing_credential_id: Option<String>,
    pub(crate) live_providers_loaded: bool,
    pub(crate) auto_sync_in_flight: bool,
    pub(crate) auto_synced_credential_ids: std::collections::HashSet<String>,
    pub provider_confirm_remove_id: Option<String>,
    pub provider_test_results: HashMap<String, qioqio_contract::api::ProviderTestResult>,
    pub live_subscriptions: Vec<qioqio_contract::api::SubscriptionAccount>,
    pub pending_oauth_flow: Option<PendingOAuthFlow>,
    pub live_model_catalog: Vec<qioqio_contract::api::Model>,
    pub live_dry_run_result: Option<qioqio_contract::api::PolicyDecision>,
    pub live_dry_run_error: Option<String>,
    pub selected_request_id: Option<String>,
    pub live_usage: Option<serde_json::Value>,
    pub live_usage_report: Option<qioqio_contract::api::UsageReport>,
    pub live_recent_requests: Vec<qioqio_contract::api::RequestLog>,
    pub live_usage_error: Option<String>,
    pub discovered_sessions: Vec<qioqio_daemon::HostedSessionRecord>,
    pub discovered_sessions_error: Option<String>,
    pub live_runtime_status: Option<qioqio_contract::api::RuntimeStatus>,
    pub live_rules: Vec<qioqio_contract::api::Rule>,
    pub live_gateway_approvals: Vec<GatewayCapabilityApproval>,
    pub live_gateway_approval_history: Vec<GatewayCapabilityApproval>,
    pub live_gateway_control_error: Option<String>,
    pub live_agents: Vec<qioqio_contract::api::Agent>,
    pub live_capabilities: Option<GatewayCapabilitiesSummary>,
    pub live_extension_pairs: Vec<ExtensionPairSession>,
    pub live_endpoints: Vec<qioqio_contract::api::EndpointConfig>,
    pub live_bypass: Option<qioqio_contract::api::BypassSnapshot>,
    pub live_integrations_error: Option<String>,
    pub live_diagnostics_checks: Vec<qioqio_contract::api::DiagnosticsCheckResult>,
    pub live_diagnostics_running: bool,
    pub live_diagnostics_error: Option<String>,
    pub live_harness_doctor: Option<HarnessDoctorSnapshot>,
    pub live_harness_doctor_error: Option<String>,
    pub env_check_report: Option<EnvCheckReport>,
    pub env_check_running: bool,
    pub env_fix_busy_id: Option<String>,
    pub high_risk_confirm_id: Option<String>,
    pub runtime_consistency: Option<RuntimeConsistencyReport>,
    pub runtime_consistency_checking: bool,
    pub runtime_consistency_repairing: bool,
    pub runtime_consistency_silent_upgrading: bool,
    pub runtime_consistency_auto_attempted_sig: Option<String>,
    pub runtime_consistency_last_error: Option<String>,
    pub runtime_consistency_dismissed_sig: Option<String>,
    pub runtime_consistency_details_open: bool,
    pub resolved_harness_bin_override: Option<std::path::PathBuf>,
}



/// Resolved execution target for a Native (`QioQio`) `qioqio-harness` turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeHarnessRoute {
    pub provider: Option<String>,
    pub model_id: Option<String>,
    /// Extra environment variables injected into the spawned `qioqio-harness` child process
    /// (for example `ANTHROPIC_BASE_URL` + `ANTHROPIC_API_KEY` pointing to loopback `qioqiod`
    /// `/v1/messages`, so Keychain-stored provider keys & OAuth subscriptions never leave `qioqiod`).
    pub extra_env: Vec<(String, String)>,
}

/// Resolved execution target for an ACP agent (`Claude Code`, `Codex`, `ZCode`, `Pi`, `Antigravity`).
///
/// When a non-Antigravity ACP agent selects a model belonging to the unified `qioqiod` Gateway
/// pool (rather than its own native ACP model list), `extra_env` points the ACP child at
/// loopback `qioqiod` `/v1` proxy so any agent can run any non-Antigravity model.
/// Antigravity (`AcpAntigravity`) ALWAYS keeps `extra_env` empty (official `agy acp` only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AcpHarnessRoute {
    pub model_id: Option<String>,
    pub extra_env: Vec<(String, String)>,
}



/// GPUI reactive entity wrapping [`DesktopStore`] and driving Tokio async mock tasks.
pub struct AppState {
    pub store: DesktopStore,
}


mod blackboard;
mod bootstrap;
mod call_trace;
mod composer_and_handoff;
mod gateway_control;
mod git_and_files;
mod modules;
mod next_suggestion;
mod oauth_and_env;
mod presets;
mod remote_ssh_and_hub;
mod summary_and_schedule;
mod threads;

pub use blackboard::BlackboardUiState;
pub use call_trace::{ThreadCopyTargets, TraceInspectorState};
pub use composer_and_handoff::{
    SpawnSlashArgs, build_spawn_subagent_prompt, parse_spawn_slash_args,
};
pub use modules::{ModulesPopover, ModulesPopupTarget};
pub use next_suggestion::ComposerNextSuggestion;
pub use summary_and_schedule::{
    ScheduleDraftState, ScheduleScope, ScheduleTriggerKind, SummaryPanelExpandState,
    SummaryQuickAddTarget, SummarySectionKind, local_tz_offset_secs,
};

#[cfg(test)]
mod tests;
