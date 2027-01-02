use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Local, Utc};
use gpui_kit::base::input::InputContent;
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
    git_create_and_checkout_branch, git_create_checkpoint, git_delete_branch, git_init_new_project,
    git_list_branches, git_list_worktrees, git_main_worktree_root, git_push_and_smart_pr,
    git_recent_commits, git_restore_checkpoint, git_stage_file, git_stage_hunk, git_worktree_add,
    git_worktree_merge_into_base, git_worktree_remove, inspect_workspace_git, list_workspace_files,
    paths_refer_to_same_dir, resolve_existing_dir, shorten_display_path, validate_git_branch_name,
};
use crate::infra::http_client::{
    AgentHttpClient, CreateGatewayProviderRequest, ExtensionPairSession,
    ExtensionResearchStatusSummary, GatewayCapabilitiesSummary, GatewayCapabilityApproval,
    GatewayProviderSummary, MockHttpMode, ProbeResponse, UpdateGatewayProviderRequest,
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
    rollback_single_session_before_user_message, rollback_thread_session_to,
    run_harness_compact_blocking, run_harness_doctor_blocking,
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
    Asset {
        id: String,
        title: String,
        scope: qioqio_assets::AssetScope,
        storage_mode: qioqio_assets::StorageMode,
        external_path: Option<String>,
        delete_source_file: bool,
    },
    AssetsBatch {
        scope: qioqio_assets::AssetScope,
        ids: Vec<String>,
        titles: Vec<String>,
        external_ref_paths: Vec<String>,
        delete_source_files: bool,
    },
    ResetConfig,
    RestoreProxy,
}

impl DeleteConfirmTarget {
    #[must_use]
    pub fn for_asset(rec: &qioqio_assets::AssetRecord) -> Self {
        Self::Asset {
            id: rec.id.clone(),
            title: rec.title.clone(),
            scope: rec.scope,
            storage_mode: rec.storage_mode,
            external_path: (rec.storage_mode == qioqio_assets::StorageMode::ExternalRef)
                .then(|| rec.external_path.clone())
                .flatten(),
            delete_source_file: false,
        }
    }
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
    /// True when the active single session uses an external ACP runtime or the Room includes ACP members.
    pub has_acp_context: bool,
    /// True when the rewound Room range contains AssistantTurns bound to isolated Task Worktrees.
    pub has_worktrees_in_range: bool,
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
    Schedules,
    RemoteAccess,
    FactCloud,
    Assets,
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
            Self::Schedules => tr(locale, "Schedules", "定时计划"),
            Self::RemoteAccess => tr(locale, "Remote Access", "远程访问"),
            Self::CallTrace => crate::i18n::tr(locale, "Call Trace", "调用轨迹"),
            Self::FactCloud => tr(locale, "Fact Cloud", "事实云"),
            Self::Assets => tr(locale, "Assets", "资产"),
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
    Browser,
    Endpoints,
}

impl IntegrationsTab {
    pub const ALL: [Self; 3] = [Self::Agents, Self::Browser, Self::Endpoints];

    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub fn label_for(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::Agents, _) => t(locale, UiText::TabExternalAgents),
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
    Skills,
    Mcp,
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
    pub const ALL: [Self; 12] = [
        Self::General,
        Self::ModelProviders,
        Self::Skills,
        Self::Mcp,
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
            (Self::Skills, _) => t(locale, UiText::TabSkills),
            (Self::Mcp, _) => t(locale, UiText::TabMcp),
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
        let map_effort = |raw: &str| {
            let v = raw.trim().to_ascii_lowercase();
            if v == "low" || v.contains("low") {
                Some(ReasoningEffort::Low)
            } else if v == "medium" || v.contains("med") {
                Some(ReasoningEffort::Medium)
            } else if v == "max" || v == "xhigh" || v.contains("max") || v.contains("extra") {
                Some(ReasoningEffort::Max)
            } else if v == "high" || v.contains("high") {
                Some(ReasoningEffort::High)
            } else {
                None
            }
        };
        let opt = acp_options.iter().find(|o| {
            o.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("thought_level"))
                || {
                    let id = o.id.to_ascii_lowercase();
                    id.contains("effort") || id.contains("reasoning") || id.contains("thinking")
                }
        });
        let model_effort_meta: Option<&[String]> = acp_options
            .iter()
            .find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            })
            .and_then(|o| {
                o.choices
                    .iter()
                    .find(|c| c.value.eq_ignore_ascii_case(model_id))
            })
            .and_then(|c| c.meta.as_ref())
            .filter(|m| !m.effort_options.is_empty())
            .map(|m| m.effort_options.as_slice());

        let mut levels = Vec::new();
        if let Some(meta_efforts) = model_effort_meta {
            for raw in meta_efforts {
                if let Some(m) = map_effort(raw)
                    && !levels.contains(&m)
                {
                    levels.push(m);
                }
            }
        } else {
            let opt = opt?;
            for ch in &opt.choices {
                if let Some(m) = map_effort(&ch.value)
                    && !levels.contains(&m)
                {
                    levels.push(m);
                }
            }
        }
        if levels.is_empty() {
            return None;
        }
        let default = opt
            .and_then(|o| o.current_value.as_deref())
            .and_then(map_effort)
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
    if s.contains("glm-5") {
        return Some(ReasoningEffortSupport {
            levels: vec![
                ReasoningEffort::Low,
                ReasoningEffort::High,
                ReasoningEffort::Max,
            ],
            default: ReasoningEffort::High,
        });
    }
    if s.contains("glm-4.5") || s.contains("thinking") {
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

/// Latest captured pane output and live status for a managed background job (`bg_*` / `mux_session`).
#[derive(Clone, Debug, Default)]
pub struct BackgroundJobOutputCache {
    pub output: String,
    pub alive: bool,
    pub error: Option<String>,
    pub loading: bool,
}

/// Only state shared by both sidebar layouts needs to be parked on a view switch.
/// Folder expansion belongs to Projects, and the three Home sections stay independent.
#[derive(Default)]
struct InactiveSidebar {
    project: Option<ProjectId>,
    query: String,
    search_open: bool,
    archive_open: bool,
}

/// Pure, headless-testable desktop application store containing all workspace data,
/// UI layout toggles, mock simulator controls, and infrastructure handles.
pub struct DesktopStore {
    pub runtime: Arc<tokio::runtime::Runtime>,
    pub config: DesktopConfig,
    pub config_path: PathBuf,
    pub db: DesktopDb,
    pub workspace_storage_error: Option<String>,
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
    pub schedule_local_recent_runs: Vec<ScheduleRunRecord>,
    pub(crate) schedule_review_links: HashMap<String, ScheduleReviewLink>,
    pub(crate) review_line: Option<ReviewLineAnchor>,
    pub(crate) schedule_history_endpoint: Option<String>,
    pub(crate) schedule_history: ScheduleHistoryViewState,
    pub(crate) schedule_notices: ScheduleNoticeState,
    pub schedule_daemon_confirmed: bool,
    pub schedule_receipts_waiting: usize,
    schedule_claim_in_flight: bool,
    schedule_receipts_in_flight: bool,
    schedule_offline_sync_in_flight: bool,
    pub(crate) schedule_mutations_in_flight: std::collections::HashSet<String>,
    conv_schedule_nl_gen: HashMap<ThreadId, u64>,
    schedule_run_endpoints: HashMap<String, String>,
    /// Tracks `turn_id -> schedule_id` for truthful completion reporting when scheduled turns finish.
    pub active_schedule_turns: HashMap<String, (String, Option<String>)>,
    /// Tracks schedule IDs created/edited offline while `qioqiod` was unreachable so reconnect syncs them up.
    pub offline_dirty_schedule_ids: std::collections::HashSet<String>,
    /// Threads currently in conversational schedule-creation mode (displays a locked non-deletable
    /// "Create scheduled task" tag in the standard Composer until confirmed or cancelled).
    pub schedule_guided_threads: std::collections::HashSet<ThreadId>,
    pub summary_expand: SummaryPanelExpandState,
    pub summary_prev_mode: SummaryPanelMode,
    pub summary_anim_generation: u64,
    pub(crate) schedule_capture_workspace_scroll: bool,
    pub(crate) schedule_page: SchedulePage,
    /// True when the user entered `SchedulePage::Editor` directly from `PrimaryMode::Workspace`
    /// so Back / Cancel returns straight to the active conversation instead of the Schedules list.
    pub(crate) schedule_editor_return_to_workspace: bool,
    pub(crate) schedule_advanced_open: bool,
    pub schedule_draft: ScheduleDraftState,
    pub desktop_client_id: String,
    pub composer_chips: Vec<ContextChip>,
    // Text is synced from the textarea; only the active draft's chips are exposed to composer actions.
    composer_draft_text: HashMap<Option<ThreadId>, InputContent>,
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
    pub pending_dock_collapsed: bool,
    pub pending_dock_selected_id: Option<String>,
    pub sidebar_open: bool,
    pub sidebar_search_open: bool,
    pub dev_mock_mode: bool,
    pub sidebar_view_mode: SidebarViewMode,
    pub sidebar_project_filter: Option<ProjectId>,
    inactive_sidebar: InactiveSidebar,
    pub expanded_project_lists: std::collections::HashSet<ProjectId>,
    pub pinned_group_open: bool,
    pub recent_group_open: bool,
    pub inbox_group_open: bool,
    pub resolved_group_open: bool,
    pub archived_group_open: bool,
    pub sidebar_search: String,
    pub(crate) sidebar_selection: crate::state::sidebar_selection::SidebarSelection,
    pub sidebar_filter: SidebarFilter,
    pub settled_shelf_open: bool,
    pub nav_history: Vec<ThreadId>,
    pub nav_index: usize,
    pub page_nav_stack: Vec<NavSnapshot>,
    pub right_dock_open: bool,
    pub right_dock_tab: RightDockTab,
    pub(crate) right_tabs: right_tabs::RightTabs,
    pub diff_review_expanded: bool,
    pub blackboard_expanded: bool,
    pub fact_cloud_expanded: bool,
    pub(crate) child_review_expanded: bool,
    pub blackboard_ui: BlackboardUiState,
    pub research_expanded: bool,
    pub research_ui: ResearchUiState,
    pub web_expanded: bool,
    pub web_tabs: HashMap<WebTabId, WebTabState>,
    pub live_views: HashMap<LiveViewId, LiveViewEntry>,
    pub(crate) dismissed_live_view_urls: HashMap<ThreadId, std::collections::HashSet<String>>,
    pub(crate) live_view_probe_in_flight: bool,
    pub(crate) last_live_view_probe_ms: i64,
    pub(crate) session_live_views_mtime_ms: HashMap<ThreadId, i64>,
    /// Tracks loopback preview/monitor origins already auto-opened per thread so manually
    /// closing or auto-expiring a preview tab does not re-open it on subsequent updates.
    pub(crate) auto_opened_web_urls: HashMap<ThreadId, std::collections::HashSet<String>>,
    /// Tracks right-dock Web tabs newly created by passive `AutoDiscovered` Live Views
    /// so delayed auto-close can also close transient preview tabs without touching tabs
    /// the user explicitly opened or navigated.
    pub(crate) auto_opened_live_view_tabs: HashMap<LiveViewId, WebTabId>,
    pub web_lru_live_order: Vec<WebTabId>,
    pub(crate) web_live_frames: HashMap<WebTabId, Arc<gpui_kit::RenderImage>>,
    pub web_viewport_bounds: Option<(u32, u32, f32)>,
    pub(crate) web_runtime: crate::infra::web_viewer::WebViewerRuntime,
    pub draft_research_tier: ResearchTier,
    pub focused_event_id: Option<String>,
    pub dev_panel_tab: DevPanelTab,
    pub terminal_open: bool,
    pub diff_view_mode: DiffViewMode,
    pub diff_scope: DiffScope,
    pub selected_diff_file_id: Option<String>,
    pub focused_timeline_item_id: Option<String>,
    pub active_timeline_dot_idx: Option<usize>,
    pub focused_outline_anchor_key: Option<String>,
    pub active_outline_heading_idx: Option<usize>,
    pub timeline_scrolled_up: bool,
    pub pending_scroll_to_bottom: bool,
    pub pending_smooth_scroll_to_bottom: bool,
    pub pending_smooth_scroll_target_y: Option<f32>,
    pub pending_smooth_terminal_scroll_to_bottom: bool,
    pub pending_restore_scroll_y: Option<f32>,
    pub thread_search: ThreadSearchState,
    pub model_picker_focus_index: Option<usize>,
    pub command_palette_open: bool,
    pub command_palette_query: String,
    pub command_palette_selected: usize,
    pub settings_tab: SettingsTab,
    pub settings_search_query: String,
    pub skills_search_query: String,
    pub mcp_search_query: String,
    pub capabilities_ui: CapabilitiesUiState,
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
    pub onboarding_import_projects: bool,
    pub model_picker_open: bool,
    pub context_popover_open: bool,
    pub speech_popover_open: bool,
    pub speech_settings_handle: crate::infra::speech::SpeechSettingsHandle,
    pub speech_recognizer: crate::infra::speech::DispatchSpeechRecognizer,
    pub speech_download: Option<crate::domain::SpeechDownloadProgress>,
    pub(crate) speech_download_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub speech_recording_started_at: Option<std::time::Instant>,
    pub speech_partial_preview: String,
    pub speech_pre_record_draft: Option<gpui_kit::base::input::InputContent>,
    pub speech_model_revision: u64,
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
    pub workspace_files_source: Option<(ThreadId, PathBuf)>,
    pub session_touched_files: Vec<String>,
    pub session_touched_files_source: Option<ThreadId>,
    pub file_tree_search: String,
    pub file_tree_search_mode: FileTreeSearchMode,
    pub file_tree_expanded_dirs: std::collections::HashSet<String>,
    pub file_tree_focus_dir: Option<String>,
    pub expanded_resolved_approvals: std::collections::HashSet<String>,
    pub expanded_submitted_ask_users: std::collections::HashSet<String>,
    pub session_changes_collapsed: std::collections::HashSet<ThreadId>,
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
    pub feedback_modal: FeedbackModalState,
    pub submitted_feedback: Vec<SubmittedFeedbackRecord>,
    pub worktree_op_in_flight: bool,
    pub recent_git_commits: Vec<(String, String)>,
    pub prompt_history: Vec<String>,
    pub prompt_history_cursor: Option<usize>,
    pub prompt_history_draft: Option<InputContent>,
    /// Per-thread Codex-style ghost next-step suggestion (`Tab` to accept in empty Composer).
    pub composer_next_suggestions: HashMap<ThreadId, ComposerNextSuggestion>,
    pub composer_suggestion_generation: u64,
    pub composer_suggestion_in_flight: HashMap<ThreadId, u64>,
    /// Background AI thread title generation tracking + active inline manual rename state.
    pub thread_title_generation: u64,
    pub thread_title_in_flight: HashMap<ThreadId, u64>,
    pub thread_rename: Option<ThreadRenameState>,
    pub active_agent_backend: AgentBackend,
    /// Per-thread bound execution agent (a live session cannot switch agents mid-thread).
    pub thread_backends: HashMap<ThreadId, AgentBackend>,
    /// Secondary confirmation state when the user requests switching agents inside a non-empty session.
    pub pending_agent_switch: Option<PendingAgentSwitch>,
    /// Secondary confirmation state when the user clicks "Undo to this point" on a user prompt.
    pub pending_undo_confirm: Option<PendingUndoConfirm>,
    /// Threads currently executing an asynchronous true rollback (blocks concurrent sends/undos).
    pub rewind_in_flight: std::collections::HashSet<ThreadId>,
    /// Prompt text restored asynchronously after a true undo completes (drained by the shell into `composer_input`).
    pub pending_restored_composer_prompt: Option<String>,
    /// Live `(thread_id, user_msg_id) -> room_feed.jsonl seq` anchor cache populated via `RoomFeedAppended`.
    pub(crate) room_msg_feed_seqs: HashMap<(ThreadId, String), u64>,
    /// In-flight `RoomRewind` receipt waiters keyed by `request_id`, tagged with owning `ThreadId`.
    #[allow(clippy::type_complexity)]
    pub(crate) pending_room_rewinds: HashMap<
        String,
        (
            ThreadId,
            tokio::sync::oneshot::Sender<Result<(u64, Vec<String>), String>>,
        ),
    >,
    pub local_acp_backends: Vec<AcpBackendStatus>,
    /// Dynamically discovered ACP `session/new` `configOptions` keyed by backend.
    pub acp_config_options: HashMap<AgentBackend, Vec<AcpDynamicConfigOption>>,
    /// ACP backends currently being probed asynchronously via `initialize` + `session/new`.
    pub acp_probe_in_flight: std::collections::HashSet<AgentBackend>,
    /// Last ACP live model probe error per backend (cleared on next successful probe).
    pub acp_probe_errors: HashMap<AgentBackend, String>,
    /// Test-only guard preventing background ACP subprocess probes during headless UI tests.
    pub disable_auto_acp_probe: bool,
    /// Test-only guard switching Feedback screenshot capture to an instant local PNG fixture
    /// during headless UI tests (always `false` in live windows, even with `QIOQIO_DEV_MOCK=1`).
    pub mock_feedback_capture: bool,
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
    /// Set to `true` after a live Git commit succeeds so `DesktopShell` clears `commit_input`.
    pub pending_clear_git_commit_input: bool,
    /// Deep-link `pairId` received from `qioqio://extension/login?pairId=<id>` so Extensions UI
    /// highlights the matching pending browser pairing entry until decided.
    pub pending_extension_pair_id: Option<String>,
    /// Incremented whenever Desktop preferences are reset to defaults so cached UI inputs resync.
    pub config_reset_gen: u64,

    // Live qioqiod runtime connections (optional; mock fallback when None)
    pub active_harness_bridge: Option<HarnessSessionBridge>,
    pub active_harness_bridge_gen: u64,
    pub active_mission_snapshot: Option<MissionSnapshotSummary>,
    pub cloud_worker_tasks: Vec<CloudWorkerTaskUiRow>,
    pub(crate) mission_alert_keys: std::collections::HashSet<String>,
    pub last_mission_control_frame: Option<qioqio_daemon::ClientFrame>,
    pub(crate) mission_steer_input: Option<(
        gpui_kit::Entity<gpui_kit::component::input::InputState>,
        gpui_kit::Subscription,
    )>,
    pub(crate) children: child_threads::ChildThreads,
    pub(crate) local_sessions: HashMap<ThreadId, LiveTurnHandle>,
    pub(crate) last_streaming_persist_at: HashMap<ThreadId, std::time::Instant>,
    pub(crate) local_approvals: HashMap<String, (ThreadId, qioqio_daemon::local_session::LocalApproval)>,
    pub(crate) local_session_status: HashMap<ThreadId, qioqio_daemon::local_session::LocalSessionStatus>,
    /// Per-thread categorized context usage breakdown (e.g. CodeBuddy `usageByCategory`).
    pub(crate) thread_context_breakdown: HashMap<ThreadId, Vec<(String, u64)>>,
    /// Per-thread selected ACP `context_window` tier value (e.g. `"300000"`, `"600000"`, `"960000"`).
    pub(crate) thread_acp_context_window: HashMap<ThreadId, String>,
    pub(crate) local_blackboard: HashMap<ThreadId, Vec<BlackboardEntrySummary>>,
    /// Cached full Blackboard snapshots fetched over Remote-SSH per thread.
    pub(crate) remote_blackboard_snapshots:
        HashMap<ThreadId, crate::state::blackboard::BlackboardSnapshot>,
    /// Cached session event-tree summaries fetched over Remote-SSH per thread.
    pub(crate) remote_session_events:
        HashMap<ThreadId, Vec<crate::state::live_turn::SessionEventSummary>>,
    /// Cached remote session paths & file-existence probes (`DesktopSessionInfo`) per thread.
    pub(crate) remote_session_info: HashMap<ThreadId, qioqio_daemon::RemoteDesktopSessionInfo>,
    /// Non-empty when a Remote-SSH file preview RPC is currently in flight.
    pub(crate) remote_file_preview_loading: Option<String>,
    pub local_background_jobs: HashMap<ThreadId, Vec<qioqio_daemon::local_session::LocalBackgroundJob>>,
    pub background_job_outputs: HashMap<(ThreadId, String), BackgroundJobOutputCache>,
    /// Pure in-memory runtime projection per `(thread_id, member_id)` for multi-agent Rooms.
    pub room_member_runtime: HashMap<(ThreadId, String), MemberRuntimeView>,
    /// Maps active private DM `turn_id` -> `(thread_id, member_id)` so streaming deltas route into
    /// `MemberRuntimeView.private_turns` without leaking into the main public room timeline.
    pub(crate) private_room_turns: HashMap<String, (ThreadId, String)>,
    /// Maps active Room `turn_id` -> `member_id` for O(1) attribution without timeline fallback.
    pub(crate) room_turn_members: HashMap<String, String>,
    /// Cancelled Room `turn_id`s whose late trailing deltas must be dropped.
    pub(crate) cancelled_room_turns: HashSet<String>,
    /// Selected Room participant shown inside `RightDockTab::ChildConversation`.
    pub selected_room_inspector: Option<(ThreadId, String)>,
    /// User toggle requesting a task-scoped isolated worktree on the next Room message send.
    pub room_next_isolation: RoomTaskIsolation,
        /// Interactive state for the Add/Edit Room Member modal.
    pub room_member_modal: Option<RoomMemberModalState>,
    pub remote_workspace: crate::state::remote_workspace::RemoteWorkspacePool,
    pub remote_ssh_modal: crate::state::remote_workspace::RemoteSshModalState,
    pub desktop_remote_hub: Option<crate::state::remote_workspace::DesktopRemoteHubHandle>,
    /// Whether the floating Remote Access modal dialog is currently open.
    pub remote_access_modal_open: bool,
    /// Whether the collapsed "Advanced Settings" accordion is open in Remote Access.
    pub remote_hub_advanced_open: bool,
    /// In-memory wall-clock timers + raw thinking buffers keyed by active `turn_id`.
    pub(crate) active_turn_timings: HashMap<String, ActiveTurnTiming>,
    /// Thinking blocks explicitly toggled by the user `(turn_id, seg_idx)` so delayed
    /// auto-collapse never overrides manual expand/collapse choices.
    pub(crate) user_toggled_thinking: HashSet<(String, Option<usize>)>,
    /// Fold keys explicitly expanded by the user for coalesced process clusters and completed-turn folds.
    pub expanded_process_folds: HashSet<String>,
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
    pub(crate) provider_probe_revision: u64,
    pub(crate) provider_key_origin: Option<url::Origin>,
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
    pub live_research_extension_status: Option<ExtensionResearchStatusSummary>,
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
    /// Guards repeated Enter presses right after a high-risk approval denial so an accidental
    /// double-Enter cannot submit a queued composer draft.
    pub high_risk_denial_enter_guard: bool,
    pub runtime_consistency: Option<RuntimeConsistencyReport>,
    pub runtime_consistency_checking: bool,
    pub runtime_consistency_repairing: bool,
    pub runtime_consistency_silent_upgrading: bool,
    pub runtime_consistency_auto_attempted_sig: Option<String>,
    pub runtime_consistency_last_error: Option<String>,
    pub runtime_consistency_dismissed_sig: Option<String>,
    pub runtime_consistency_details_open: bool,
    pub resolved_harness_bin_override: Option<std::path::PathBuf>,
    pub fact_cloud: FactCloudExplorerState,
    pub assets: AssetSpaceState,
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
    pub(crate) last_submitted_turn: Option<(String, String)>,
}


pub(crate) mod assets;
mod auto_title;
mod blackboard;
mod bootstrap;
mod call_trace;
pub mod capabilities_ops;
mod composer_and_handoff;
mod fact_cloud;
mod feedback;
mod gateway_control;
mod git_and_files;
pub mod live_views;
mod mission_queue;
mod modules;
pub(crate) mod child_threads;
pub(crate) mod child_transcript;
pub(crate) mod right_tabs;
mod local_session;
mod next_suggestion;
mod oauth_and_env;
mod presets;
mod presets_showcases;
mod remote_hub_catalog;
mod remote_hub_commands;
mod remote_hub_dock_ops;
mod remote_hub_settings_ops;
mod remote_hub_thread_ops;
mod remote_ssh_and_hub;
mod remote_ssh_ops;
mod research;
mod room;
mod speech;
mod summary_and_schedule;
mod thread_search;
mod threads;
mod turn_projection;
pub mod web_tabs;

pub(crate) use turn_projection::*;
pub use turn_projection::sanitize_thinking_text;

pub use assets::{
    AssetEditorModalState, AssetGraphSubView, AssetScopeCounts, AssetScopeFilter, AssetSpaceState,
    AssetViewMode, M16LiveStatus, StructuredImportMode, StructuredImportWizardState,
};
pub use auto_title::{ThreadRenameState, ThreadRenameSurface};
pub use blackboard::{BlackboardActivation, BlackboardUiState};
pub use call_trace::{ThreadCopyTargets, TraceInspectorState};
mod capabilities_sync;
mod gateway_helpers;
pub use capabilities_ops::{
    ACP_TARGET_AGENT_OPTIONS, CapabilitiesUiState, CapabilityScopeFilter, McpAddModalState,
    McpAddTab, McpProbeState, SkillAddModalState, SkillAddTab,
};
pub use thread_search::{
    ThreadSearchMatch, ThreadSearchResults, ThreadSearchState, ThreadSearchTarget,
    compute_thread_search_results, find_match_byte_ranges, markdown_visible_text,
};
pub use fact_cloud::{
    FactCloudExplorerState, FactCloudTab, GraphDragState, fact_version_drift_warning,
    resolve_desktop_facts_dir,
};
pub use feedback::{
    FEEDBACK_MAX_ATTACHMENTS, FeedbackAttachment, FeedbackCategory, FeedbackModalState,
    SubmittedFeedbackRecord,
};
pub use modules::{ModulesPopover, ModulesPopupTarget};
pub use next_suggestion::ComposerNextSuggestion;
pub(crate) use remote_hub_catalog::{
    build_remote_host_catalog, local_project_roots, resolve_thread_workdir,
};
pub(crate) use remote_hub_settings_ops::{
    project_schedules_snapshot, project_settings_overview,
};
#[cfg(test)]
pub(crate) use remote_hub_catalog::resolve_agent_backend_input;
pub use research::{ResearchChannelReadiness, ResearchUiState};
pub use room::{ParsedRoomTargets, RoomDispatchPlan, RoomMemberModalState, parse_room_mentions};
mod schedule_binding;
pub(crate) mod schedule_conversation;
pub(crate) mod session_files;
mod schedule_nl;
mod schedule_review;
mod schedule_notices;
pub use schedule_nl::{ParsedNlScheduleDraft, parse_nl_schedule_draft_json};
use schedule_notices::ScheduleNoticeState;
pub(crate) use schedule_review::{ReviewLineAnchor, ScheduleReviewLink};
pub(crate) use summary_and_schedule::{ScheduleHistoryFilter, ScheduleHistoryScope, ScheduleHistoryViewState, SchedulePage};
pub use summary_and_schedule::{
    ScheduleDraftState, ScheduleScope, ScheduleTriggerKind, SummaryPanelExpandState,
    SummaryQuickAddTarget, SummarySectionKind, local_tz_offset_secs,
};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod runtime_resilience_tests;
#[cfg(test)]
mod room_tests;
