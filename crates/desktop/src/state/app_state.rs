use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use gpui_kit::Context;
use uuid::Uuid;

use crate::domain::*;
use crate::i18n::{LanguagePreference, Locale, UiText, t};
use crate::infra::config::{
    CODE_FONT_SIZE_MAX, CODE_FONT_SIZE_MIN, DesktopConfig, RemoteDaemonProfile, UI_FONT_SIZE_MAX,
    UI_FONT_SIZE_MIN, WindowCloseBehavior,
};
use crate::infra::db::{DbStats, DesktopDb};
use crate::theme::CodeThemePreference;
use crate::infra::env_check::{
    DetectedCredentialKind, DetectedLocalCredential, EnvCheckReport, EnvFixAction,
    run_env_self_check_blocking, run_migrate_legacy_credentials_blocking,
    run_npm_global_install_blocking, scan_local_compliant_credentials,
};
use crate::infra::git::{
    WorkspaceGitSnapshot, detect_git_branch, git_changed_files_since_ref, git_checkout_branch,
    git_clone_repo, git_commit_staged, git_create_checkpoint, git_init_new_project,
    git_list_branches, git_push_and_smart_pr, git_recent_commits, git_restore_checkpoint,
    git_stage_file, git_stage_hunk, git_worktree_add, git_worktree_merge_into_base,
    git_worktree_remove, inspect_workspace_git, list_workspace_files, resolve_existing_dir,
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
use crate::infra::terminal::EmbeddedTerminal;
use crate::state::harness_bridge::{HarnessSessionBridge, HarnessUiDelta};
use crate::state::live_turn::{
    AcpConfigChoice, AcpDynamicConfigOption, BlackboardEntrySummary, HarnessDoctorSnapshot,
    LiveTurnEvent, LiveTurnHandle, LiveTurnRequest, SessionEventSummary,
    append_workspace_blackboard_entry, find_qioqio_harness_bin, load_thread_session_events,
    load_workspace_blackboard_entries, rollback_thread_session_to, run_harness_doctor_blocking,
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
            (Self::Browser, Locale::ZhCn) => "浏览器扩展",
            (Self::Browser, Locale::EnUs) => "Browser Extension",
            (Self::Endpoints, Locale::ZhCn) => "端点与绕过",
            (Self::Endpoints, Locale::EnUs) => "Endpoints & Bypass",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    General,
    Environment,
    Appearance,
    Models,
    Gateway,
    GitWorktrees,
    StorageToml,
}

impl SettingsTab {
    pub const ALL: [Self; 6] = [
        Self::General,
        Self::Environment,
        Self::Gateway,
        Self::Models,
        Self::GitWorktrees,
        Self::StorageToml,
    ];

    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    pub fn label_for(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::General | Self::Appearance, _) => t(locale, UiText::SettingsGeneralTitle),
            (Self::Environment, _) => t(locale, UiText::TabEnvironment),
            (Self::Gateway, Locale::ZhCn) => "安全与审批",
            (Self::Gateway, Locale::EnUs) => "Security & Approvals",
            (Self::Models, Locale::ZhCn) => "网络与服务",
            (Self::Models, Locale::EnUs) => "Network & Service",
            (Self::GitWorktrees, Locale::ZhCn) => "项目与 Worktree",
            (Self::GitWorktrees, Locale::EnUs) => "Projects & Worktrees",
            (Self::StorageToml, Locale::ZhCn) => "诊断与高级",
            (Self::StorageToml, Locale::EnUs) => "Diagnostics & Advanced",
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
    pub composer_chips: Vec<ContextChip>,

    // Terminal drawer tabs (real alacritty_terminal instances)
    pub terminals: Vec<EmbeddedTerminal>,
    pub active_terminal_idx: usize,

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
    pub pinned_group_open: bool,
    pub recent_group_open: bool,
    pub sidebar_search: String,
    pub sidebar_filter: SidebarFilter,
    pub settled_shelf_open: bool,
    pub nav_history: Vec<ThreadId>,
    pub nav_index: usize,
    pub page_nav_stack: Vec<NavSnapshot>,
    pub right_dock_open: bool,
    pub right_dock_tab: RightDockTab,
    pub dev_panel_tab: DevPanelTab,
    pub terminal_open: bool,
    pub diff_view_mode: DiffViewMode,
    pub diff_scope: DiffScope,
    pub selected_diff_file_id: Option<String>,
    pub focused_timeline_item_id: Option<String>,
    pub timeline_scrolled_up: bool,
    pub pending_scroll_to_bottom: bool,
    pub pending_restore_scroll_y: Option<f32>,
    pub model_picker_focus_index: Option<usize>,
    pub command_palette_open: bool,
    pub command_palette_query: String,
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
    pub git_modal_open: bool,
    pub onboarding_open: bool,
    pub onboarding_agents_expanded: bool,
    pub onboarding_enabled_agents: Vec<String>,
    pub onboarding_import_projects: bool,
    pub model_picker_open: bool,
    pub model_picker_query: String,
    pub model_picker_provider: Option<String>,
    pub composer_popup: Option<ComposerPopupKind>,
    pub composer_popup_query: String,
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
    pub recent_git_commits: Vec<(String, String)>,
    pub prompt_history: Vec<String>,
    pub prompt_history_cursor: Option<usize>,
    pub prompt_history_draft: Option<String>,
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
}

impl DesktopStore {
    pub fn bootstrap(
        runtime: Arc<tokio::runtime::Runtime>,
        config_path: PathBuf,
        db_path: PathBuf,
        in_memory_db: bool,
        logs: TracingRingBuffer,
    ) -> Self {
        let mut config = DesktopConfig::load_or_default(&config_path).unwrap_or_default();
        if let Ok(raw_theme) = std::env::var("QIOQIO_DESKTOP_THEME") {
            match raw_theme.trim().to_ascii_lowercase().as_str() {
                "cream" | "qioqio-cream" | "qioqio_cream" => {
                    config.theme_mode = ThemePreference::QioQioCream;
                }
                "midnight" | "qioqio-midnight" | "qioqio_midnight" => {
                    config.theme_mode = ThemePreference::QioQioMidnight;
                }
                "system" | "qioqio" | "qioqio-system" | "qioqio_system" => {
                    config.theme_mode = ThemePreference::System;
                }
                "light" | "white" => config.theme_mode = ThemePreference::Light,
                "night" | "black" | "dark" => config.theme_mode = ThemePreference::Dark,
                _ => {}
            }
        }
        if let Ok(raw_dev) = std::env::var("QIOQIO_DESKTOP_DEV_PANEL") {
            let on = matches!(
                raw_dev.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on"
            );
            config.dev_panel_open_on_start = on;
            if on {
                config.show_developer_tools = true;
            }
        }
        let initial_mode = match std::env::var("QIOQIO_DESKTOP_MODE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "resources" => PrimaryMode::Resources,
            "integrations" => PrimaryMode::Integrations,
            "settings" => PrimaryMode::Settings,
            _ => PrimaryMode::Workspace,
        };
        let initial_resources_tab = match std::env::var("QIOQIO_DESKTOP_RESOURCES_TAB")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "routing" => ResourcesTab::Routing,
            "usage" => ResourcesTab::Usage,
            _ => ResourcesTab::Providers,
        };
        let initial_integrations_tab = match std::env::var("QIOQIO_DESKTOP_INTEGRATIONS_TAB")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "capabilities" | "skills" | "mcp" => IntegrationsTab::Capabilities,
            "browser" | "extension" => IntegrationsTab::Browser,
            "endpoints" | "bypass" => IntegrationsTab::Endpoints,
            _ => IntegrationsTab::Agents,
        };
        let initial_settings_tab = match std::env::var("QIOQIO_DESKTOP_SETTINGS_TAB")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "env" | "environment" | "check" | "doctor" => SettingsTab::Environment,
            "security" | "approvals" | "gateway" => SettingsTab::Gateway,
            "network" | "service" => SettingsTab::Models,
            "workspace" | "git" => SettingsTab::GitWorktrees,
            "diagnostics" | "advanced" => SettingsTab::StorageToml,
            _ => SettingsTab::General,
        };
        let initial_selected_provider = std::env::var("QIOQIO_DESKTOP_SELECT_PROVIDER")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let mut preset_handoff_demo = false;
        if let Ok(preset) = std::env::var("QIOQIO_DESKTOP_PRESET") {
            match preset.trim().to_ascii_lowercase().as_str() {
                "pending_approval" | "approval" => {
                    config.default_preset = PresetId::PendingHighRiskApproval;
                    config.use_in_memory_db = true;
                }
                "idle" => {
                    config.default_preset = PresetId::IdleWorkspace;
                    config.use_in_memory_db = true;
                }
                "handoff" => {
                    config.default_preset = PresetId::IdleWorkspace;
                    config.use_in_memory_db = true;
                    preset_handoff_demo = true;
                }
                _ => {}
            }
        }
        let initial_approvals_open = std::env::var("QIOQIO_DESKTOP_APPROVALS")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
            .unwrap_or(false);
        let db = if in_memory_db || config.use_in_memory_db {
            DesktopDb::open_in_memory().expect("in-memory sqlite db")
        } else {
            DesktopDb::open_file(&db_path)
                .or_else(|_| DesktopDb::open_in_memory())
                .expect("sqlite db")
        };

        let explicit_preset_env = std::env::var("QIOQIO_DESKTOP_PRESET")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let snapshot = match db.load_workspace() {
            Ok(Some(loaded)) => loaded,
            _ => {
                if in_memory_db || config.use_in_memory_db || explicit_preset_env.is_some() {
                    let snap = build_preset_snapshot(config.default_preset);
                    let _ = db.seed_snapshot(&snap);
                    snap
                } else {
                    WorkspaceSnapshot {
                        projects: Vec::new(),
                        threads: Vec::new(),
                        active_thread_id: None,
                        timelines: HashMap::new(),
                        diffs: HashMap::new(),
                        queued_messages: HashMap::new(),
                        open_diff_panel: false,
                        open_terminal: false,
                    }
                }
            }
        };
        let last_db_stats = db.stats().unwrap_or_default();

        let http_client = AgentHttpClient::new(config.mock_network_latency_ms);
        if let Some(gw_cfg) = config.resolve_gateway_endpoint() {
            http_client.configure_gateway(Some(gw_cfg));
        }
        let terminals = vec![
            EmbeddedTerminal::new("term-1", "zsh · worktree", "~/qioqio-harness"),
            EmbeddedTerminal::new("term-2", "cargo watch", "~/qioqio-harness"),
        ];

        let selected_diff_file_id = snapshot
            .active_thread_id
            .as_ref()
            .and_then(|tid| snapshot.diffs.get(tid))
            .and_then(|files| files.first())
            .map(|f| f.id.clone());

        let right_dock_open = config.dev_panel_open_on_start || snapshot.open_diff_panel;
        let right_dock_tab = if snapshot.open_diff_panel {
            RightDockTab::Diff
        } else {
            RightDockTab::DevPanel
        };

        tracing::info!(
            db = db.path_label(),
            preset = ?config.default_preset,
            "qioqio-desktop store bootstrapped"
        );

        let initial_history: Vec<ThreadId> = snapshot.active_thread_id.iter().cloned().collect();
        let initial_thread_backends: HashMap<ThreadId, AgentBackend> = snapshot
            .threads
            .iter()
            .map(|t| (t.id.clone(), t.agent_backend))
            .collect();
        let initial_active_backend = snapshot
            .active_thread_id
            .as_ref()
            .and_then(|tid| initial_thread_backends.get(tid).copied())
            .unwrap_or_default();

        let mut store = Self {
            runtime,
            diff_view_mode: config.diff_view_mode,
            current_preset: config.default_preset,
            config,
            config_path,
            db,
            http_client,
            logs,
            highlighter: SyntaxHighlighter::new(),
            projects: snapshot.projects,
            threads: snapshot.threads,
            active_thread_id: snapshot.active_thread_id,
            timelines: snapshot.timelines,
            diffs: snapshot.diffs,
            queued_messages: snapshot.queued_messages,
            composer_chips: Vec::new(),
            terminals,
            active_terminal_idx: 0,
            primary_mode: initial_mode,
            resources_tab: initial_resources_tab,
            integrations_tab: initial_integrations_tab,
            rail_open: false,
            approvals_drawer_open: initial_approvals_open,
            sidebar_open: true,
            sidebar_search_open: false,
            dev_mock_mode: DesktopConfig::dev_mock_enabled(),
            sidebar_view_mode: SidebarViewMode::Workbench,
            sidebar_project_filter: None,
            pinned_group_open: true,
            recent_group_open: true,
            sidebar_search: String::new(),
            sidebar_filter: SidebarFilter::All,
            settled_shelf_open: true,
            nav_history: initial_history,
            nav_index: 0,
            page_nav_stack: Vec::new(),
            right_dock_open,
            right_dock_tab,
            dev_panel_tab: DevPanelTab::Presets,
            terminal_open: snapshot.open_terminal,
            diff_scope: DiffScope::Uncommitted,
            selected_diff_file_id,
            focused_timeline_item_id: None,
            timeline_scrolled_up: false,
            pending_scroll_to_bottom: false,
            pending_restore_scroll_y: None,
            model_picker_focus_index: None,
            command_palette_open: false,
            command_palette_query: String::new(),
            settings_open: false,
            settings_tab: initial_settings_tab,
            git_modal_open: false,
            onboarding_open: false,
            onboarding_agents_expanded: true,
            onboarding_enabled_agents: vec!["Claude".into(), "QioQio Native".into()],
            onboarding_import_projects: true,
            model_picker_open: false,
            model_picker_query: String::new(),
            model_picker_provider: None,
            composer_popup: None,
            composer_popup_query: String::new(),
            provider_search_query: String::new(),
            workspace_files: Vec::new(),
            file_tree_search: String::new(),
            file_tree_search_mode: FileTreeSearchMode::Name,
            file_tree_expanded_dirs: std::collections::HashSet::new(),
            file_tree_preview_path: None,
            file_tree_preview_content: None,
            diff_filter: String::new(),
            local_skills: discover_local_skills(None),
            git_branches: Vec::new(),
            recent_git_commits: Vec::new(),
            prompt_history: Vec::new(),
            prompt_history_cursor: None,
            prompt_history_draft: None,
            active_agent_backend: initial_active_backend,
            thread_backends: initial_thread_backends,
            pending_agent_switch: None,
            pending_undo_confirm: None,
            local_acp_backends: probe_local_acp_backends(),
            acp_config_options: HashMap::new(),
            acp_probe_in_flight: std::collections::HashSet::new(),
            acp_probe_errors: HashMap::new(),
            disable_auto_acp_probe: false,
            toasts: Vec::new(),
            sim_generation: 1,
            sim_paused: false,
            dev_inject_tool_kind: ToolKind::Bash,
            dev_inject_tool_status: ToolStatus::Success,
            last_http_probe: None,
            last_http_error: None,
            last_db_stats,
            active_harness_bridge: None,
            active_live_turn: None,
            live_turn_env_overrides: Vec::new(),
            live_providers: Vec::new(),
            live_providers_error: None,
            selected_provider_id: initial_selected_provider,
            add_provider_open: false,
            provider_modal_tab: ProviderModalTab::ApiKey,
            editing_provider_id: None,
            provider_modal_test_result: None,
            provider_modal_testing: false,
            credential_scan_modal_open: false,
            delete_confirm_modal: None,
            add_provider_template: 0,
            add_provider_protocol: "anthropic".to_owned(),
            add_provider_error: None,
            add_provider_submitting: false,
            detected_local_credentials: Vec::new(),
            scanning_local_credentials: false,
            importing_credential_id: None,
            provider_confirm_remove_id: None,
            provider_test_results: HashMap::new(),
            live_subscriptions: Vec::new(),
            pending_oauth_flow: None,
            live_model_catalog: Vec::new(),
            live_dry_run_result: None,
            live_dry_run_error: None,
            selected_request_id: None,
            live_usage: None,
            live_usage_report: None,
            live_recent_requests: Vec::new(),
            live_usage_error: None,
            discovered_sessions: Vec::new(),
            discovered_sessions_error: None,
            live_runtime_status: None,
            live_rules: Vec::new(),
            live_gateway_approvals: Vec::new(),
            live_gateway_approval_history: Vec::new(),
            live_gateway_control_error: None,
            live_agents: Vec::new(),
            live_capabilities: None,
            live_extension_pairs: Vec::new(),
            live_endpoints: Vec::new(),
            live_bypass: None,
            live_integrations_error: None,
            live_diagnostics_checks: Vec::new(),
            live_diagnostics_running: false,
            live_diagnostics_error: None,
            live_harness_doctor: None,
            live_harness_doctor_error: None,
            env_check_report: None,
            env_check_running: false,
            env_fix_busy_id: None,
            high_risk_confirm_id: None,
        };
        store.deduplicate_empty_draft_threads();
        if let Ok(raw_proj) = std::env::var("QIOQIO_DESKTOP_OPEN_PROJECT")
            && let Some(dir) = resolve_existing_dir(&raw_proj)
        {
            store.add_project_from_path(&dir);
        }
        if std::env::var("QIOQIO_DESKTOP_OPEN_DIFF")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.right_dock_open = true;
            store.right_dock_tab = RightDockTab::Diff;
        }
        if std::env::var("QIOQIO_DESKTOP_OPEN_TREE")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.right_dock_open = true;
            store.right_dock_tab = RightDockTab::SessionTree;
        }
        if std::env::var("QIOQIO_DESKTOP_OPEN_TERMINAL")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.terminal_open = true;
        }
        if std::env::var("QIOQIO_DESKTOP_EMPTY")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.primary_mode = PrimaryMode::Workspace;
            store.create_thread(None, Some("新建对话".to_owned()));
        }
        if std::env::var("QIOQIO_DESKTOP_DEMO_TOASTS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
        {
            store.push_toast(
                ToastLevel::Success,
                "Saved desktop.toml",
                Some("/home/hunter/.qioqio/desktop/desktop.toml".to_owned()),
            );
            store.push_toast(
                ToastLevel::Warning,
                "Rate limit approaching",
                Some("Upstream quota at 84% for this window".to_owned()),
            );
            store.push_toast(
                ToastLevel::Error,
                "Provider connection failed",
                Some("HTTP 401 from configured endpoint; inspect Keychain".to_owned()),
            );
        }
        if preset_handoff_demo {
            let src_tid = store
                .threads
                .iter()
                .find(|t| t.id == "th-t3-term")
                .map(|t| t.id.clone())
                .unwrap_or_else(|| "th-desktop-ui".to_owned());
            let payload = store.build_session_handoff_prompt(
                &src_tid,
                AgentBackend::AcpClaudeCode,
                AgentBackend::AcpCodex,
            );
            let req = PendingAgentSwitch {
                from_backend: AgentBackend::AcpClaudeCode,
                to_backend: AgentBackend::AcpCodex,
                source_thread_id: src_tid,
                source_title: "Rate limiter middleware audit".to_owned(),
                message_count: 2,
                turn_count: 1,
                preview_summary: payload.clone(),
            };
            store.active_agent_backend = AgentBackend::AcpCodex;
            let new_tid = store.create_thread(
                Some("proj-qioqio".to_owned()),
                Some("Rate limiter middleware audit · Codex".to_owned()),
            );
            store.set_thread_agent_backend(&new_tid, AgentBackend::AcpCodex);
            let _ = store.submit_session_handoff(&req, &payload);
            if let Some(items) = store.timelines.get_mut(&new_tid) {
                for item in items.iter_mut() {
                    if let TimelineItem::SessionHandoff { status, .. } = item {
                        *status = HandoffStatus::Delivered;
                    }
                    if let TimelineItem::AssistantTurn {
                        thinking,
                        work_log,
                        markdown,
                        is_streaming,
                        duration_ms,
                        tokens_in,
                        tokens_out,
                        ..
                    } = item
                    {
                        if let Some(tb) = thinking {
                            tb.is_active = false;
                            tb.expanded = false;
                            tb.duration_ms = 1_120;
                            tb.text = "Reviewed compressed context from Claude Code and inspected middleware checks.".into();
                        }
                        work_log.push(WorkLogEntry {
                            id: "wl-handoff-sub-1".into(),
                            kind: ToolKind::SubAgent,
                            title: "Delegate boundary check to Claude Code".into(),
                            target: "spawn_subagent(agent=\"claude_code\", role=\"Audit Reviewer\")".into(),
                            status: ToolStatus::Success,
                            duration_ms: 840,
                            summary: "Verified sliding window lock ordering".into(),
                            detail_output: "Checked src/rate_limit.rs".into(),
                            expanded: false,
                            diff_stats: None,
                            delegated_agent: Some(AgentBackend::AcpClaudeCode),
                        });
                        *markdown = "已接续上一会话的压缩上下文，核对了限流中间件与核心分支测试。\n\n```rust\npub fn check_window(tokens: usize, limit: usize) -> bool {\n    tokens <= limit\n}\n```".into();
                        *is_streaming = false;
                        *duration_ms = 1_960;
                        *tokens_in = 4_200;
                        *tokens_out = 185;
                    }
                }
            }
            if let Some(t) = store.threads.iter_mut().find(|t| t.id == new_tid) {
                t.status = SessionStatus::Completed;
                t.updated_at = "刚刚".into();
                t.last_activity_ms = Utc::now().timestamp_millis() - 5_000;
            }
            store.timelines.entry(new_tid.clone()).or_default().push(
                TimelineItem::UserMessage {
                    id: "u-handoff-followup".into(),
                    text: "继续补充集成测试覆盖。".into(),
                    chips: Vec::new(),
                    timestamp: "10:31".into(),
                },
            );
            store.timelines.entry(new_tid).or_default().push(
                TimelineItem::AssistantTurn {
                    id: "a-handoff-followup".into(),
                    model_id: "gpt-5.3-codex".into(),
                    agent_backend: Some(AgentBackend::AcpCodex),
                    thinking: None,
                    work_log: Vec::new(),
                    work_log_collapsed: false,
                    markdown: "已补充针对并发窗口边界的回归测试用例并验证通过。".into(),
                    is_streaming: false,
                    duration_ms: 680,
                    tokens_in: 1_840,
                    tokens_out: 96,
                    cached_tokens: 1_200,
                    cost_usd: 0.0,
                },
            );
        }
        store.refresh_local_skills();
        store.refresh_discovered_sessions();
        store
    }

    /// Counts all currently pending approvals across both Harness tool HITL cards and Gateway
    /// capability approvals (preserving their distinct execution semantics).
    pub fn pending_approvals_count(&self) -> usize {
        let harness_pending: usize = self
            .timelines
            .values()
            .flat_map(|items| items.iter())
            .filter(|item| {
                matches!(
                    item,
                    TimelineItem::ApprovalCard {
                        resolution: None,
                        ..
                    }
                )
            })
            .count();
        harness_pending + self.live_gateway_approvals.len()
    }

    /// Collects pending Harness tool HITL items
    /// `(thread_id, card_id, tier, tool_name, target, command_preview, reason)`.
    pub fn pending_harness_approvals(
        &self,
    ) -> Vec<(ThreadId, String, ApprovalTier, String, String, String, String)> {
        let mut out = Vec::new();
        for (tid, items) in &self.timelines {
            for item in items {
                if let TimelineItem::ApprovalCard {
                    id,
                    tier,
                    tool_name,
                    target,
                    preview,
                    reason,
                    resolution: None,
                } = item
                {
                    out.push((
                        tid.clone(),
                        id.clone(),
                        *tier,
                        tool_name.clone(),
                        target.clone(),
                        preview.clone(),
                        reason.clone(),
                    ));
                }
            }
        }
        out
    }

    /// Collects resolved Harness tool HITL items for the Settings approval audit history.
    pub fn resolved_harness_approvals(
        &self,
    ) -> Vec<(ThreadId, String, ApprovalTier, String, String, ApprovalDecision)> {
        let mut out = Vec::new();
        for (tid, items) in &self.timelines {
            for item in items {
                if let TimelineItem::ApprovalCard {
                    id,
                    tier,
                    tool_name,
                    preview,
                    resolution: Some(decision),
                    ..
                } = item
                {
                    out.push((
                        tid.clone(),
                        id.clone(),
                        *tier,
                        tool_name.clone(),
                        preview.clone(),
                        *decision,
                    ));
                }
            }
        }
        out
    }

    pub fn active_thread(&self) -> Option<&Thread> {
        let id = self.active_thread_id.as_ref()?;
        self.threads.iter().find(|t| &t.id == id)
    }

    pub fn active_thread_mut(&mut self) -> Option<&mut Thread> {
        let id = self.active_thread_id.clone()?;
        self.threads.iter_mut().find(|t| t.id == id)
    }

    pub fn active_project(&self) -> Option<&Project> {
        let thread = self.active_thread()?;
        self.projects.iter().find(|p| p.id == thread.project_id)
    }

    pub fn active_timeline(&self) -> &[TimelineItem] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.timelines.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn active_diffs(&self) -> &[DiffFile] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.diffs.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn active_queued(&self) -> &[QueuedMessage] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.queued_messages.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn current_snapshot(&self) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            projects: self.projects.clone(),
            threads: self.threads.clone(),
            active_thread_id: self.active_thread_id.clone(),
            timelines: self.timelines.clone(),
            diffs: self.diffs.clone(),
            queued_messages: self.queued_messages.clone(),
            open_diff_panel: self.right_dock_open && self.right_dock_tab == RightDockTab::Diff,
            open_terminal: self.terminal_open,
        }
    }

    /// Reads the local `qioqiod` hosted-session discovery snapshot (`qioqiod-sessions.json`)
    /// into `discovered_sessions` without blocking on network IO.
    pub fn refresh_discovered_sessions(&mut self) -> usize {
        let path = self.config.resolve_session_registry_path();
        if !path.exists() {
            self.discovered_sessions.clear();
            self.discovered_sessions_error = None;
            return 0;
        }
        match qioqio_daemon::HostedSessionsSnapshot::read_from_path(&path) {
            Ok(snapshot) => {
                self.discovered_sessions = snapshot.sessions;
                self.discovered_sessions_error = None;
                self.discovered_sessions.len()
            }
            Err(err) => {
                self.discovered_sessions.clear();
                self.discovered_sessions_error = Some(err.to_string());
                0
            }
        }
    }

    /// Selects or creates a dedicated thread bound to a live `qioqiod`-hosted Harness session.
    pub fn ensure_live_session_thread(&mut self, session_id: &str) -> ThreadId {
        let title = format!("Live · {session_id}");
        if let Some(existing) = self
            .threads
            .iter()
            .find(|t| t.title == title)
            .map(|t| t.id.clone())
        {
            self.select_thread(&existing);
            return existing;
        }
        self.create_thread(None, Some(title))
    }

    pub fn refresh_db_stats(&mut self) {
        if let Ok(stats) = self.db.stats() {
            self.last_db_stats = stats;
        }
    }

    pub fn push_toast(&mut self, level: ToastLevel, title: impl Into<String>, detail: Option<String>) {
        let id = Uuid::new_v4().to_string();
        let title_s = title.into();
        tracing::info!(?level, title = %title_s, "toast notification");
        if let Some(pos) = self
            .toasts
            .iter()
            .position(|t| t.level == level && t.title == title_s && t.detail == detail)
        {
            let mut existing = self.toasts.remove(pos);
            existing.repeat_count = existing.repeat_count.saturating_add(1);
            existing.id = id;
            self.toasts.push(existing);
            return;
        }
        self.toasts.push(ToastMessage {
            id,
            level,
            title: title_s,
            detail,
            repeat_count: 1,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    pub fn dismiss_toast(&mut self, id: &str) {
        self.toasts.retain(|t| t.id != id);
    }

    pub fn clear_toasts(&mut self) {
        self.toasts.clear();
    }

    pub fn apply_preset(&mut self, preset: PresetId) {
        self.sim_generation += 1;
        self.sim_paused = false;
        self.current_preset = preset;
        let snap = build_preset_snapshot(preset);
        let _ = self.db.seed_snapshot(&snap);
        self.projects = snap.projects;
        self.threads = snap.threads;
        self.active_thread_id = snap.active_thread_id;
        self.timelines = snap.timelines;
        self.diffs = snap.diffs;
        self.queued_messages = snap.queued_messages;
        self.thread_backends = self
            .threads
            .iter()
            .map(|t| (t.id.clone(), t.agent_backend))
            .collect();
        self.active_agent_backend = self
            .active_thread_id
            .as_deref()
            .map(|tid| self.thread_agent_backend(tid))
            .unwrap_or_default();
        if snap.open_diff_panel {
            self.right_dock_open = true;
            self.right_dock_tab = RightDockTab::Diff;
        }
        if snap.open_terminal {
            self.terminal_open = true;
        }
        self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
        self.focused_timeline_item_id = None;
        self.timeline_scrolled_up = false;
        self.pending_scroll_to_bottom = true;
        self.refresh_db_stats();
        tracing::info!(preset = preset.title(), "loaded mock preset");
        self.push_toast(
            ToastLevel::Info,
            format!("Preset: {}", preset.title()),
            Some(preset.description().to_string()),
        );
    }

    /// Loads developer showcase mock data into the workbench (gated behind `QIOQIO_DEV_MOCK=1` in UI).
    pub fn load_mock_showcase(&mut self) {
        self.apply_preset(PresetId::IdleWorkspace);
    }

    /// Resets the workspace back to a clean empty real-user state (zero mock projects/threads/diffs).
    pub fn reset_to_clean_workspace(&mut self) {
        self.sim_generation += 1;
        self.sim_paused = false;
        let empty = WorkspaceSnapshot {
            projects: Vec::new(),
            threads: Vec::new(),
            active_thread_id: None,
            timelines: HashMap::new(),
            diffs: HashMap::new(),
            queued_messages: HashMap::new(),
            open_diff_panel: false,
            open_terminal: false,
        };
        let _ = self.db.seed_snapshot(&empty);
        self.projects.clear();
        self.threads.clear();
        self.active_thread_id = None;
        self.timelines.clear();
        self.diffs.clear();
        self.queued_messages.clear();
        self.thread_backends.clear();
        self.active_agent_backend = AgentBackend::Native;
        self.selected_diff_file_id = None;
        self.focused_timeline_item_id = None;
        self.timeline_scrolled_up = false;
        self.nav_history.clear();
        self.nav_index = 0;
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Info,
            "Workspace Reset",
            Some("Cleared mock data; ready for real local projects.".into()),
        );
    }

    /// Records dynamically discovered ACP `configOptions` for the given executor id (or active backend).
    pub fn record_acp_capabilities(
        &mut self,
        executor_id: &str,
        options: Vec<AcpDynamicConfigOption>,
    ) {
        if options.is_empty() {
            return;
        }
        let lower = executor_id.to_ascii_lowercase();
        let backend = if lower.contains("zcode") {
            AgentBackend::AcpZcode
        } else if lower.contains("antigravity") || lower.contains("agy") {
            AgentBackend::AcpAntigravity
        } else if lower.contains("claude") {
            AgentBackend::AcpClaudeCode
        } else if lower.contains("codex") {
            AgentBackend::AcpCodex
        } else if lower.contains("pi") {
            AgentBackend::AcpPi
        } else {
            self.active_agent_backend
        };
        self.acp_config_options.insert(backend, options);
        self.acp_probe_errors.remove(&backend);
        self.sync_active_thread_model_for_acp(backend);
        self.reconcile_active_reasoning_effort();
    }

    /// Returns the number of live probed model choices for `backend` (`0` if unprobed).
    pub fn acp_probed_model_count(&self, backend: AgentBackend) -> usize {
        self.acp_config_options
            .get(&backend)
            .and_then(|opts| {
                opts.iter().find(|o| {
                    o.category
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                        || o.id.eq_ignore_ascii_case("model")
                })
            })
            .map_or(0, |opt| opt.choices.len())
    }

    /// Loads a bounded UTF-8 preview for `rel_path` inside the active workspace (for File Tree drawer).
    pub fn open_file_tree_preview(&mut self, rel_path: &str) {
        self.file_tree_preview_path = Some(rel_path.to_owned());
        if rel_path.contains("..") || std::path::Path::new(rel_path).is_absolute() {
            self.file_tree_preview_content =
                Some("// Preview blocked: path must remain inside active workspace.".to_owned());
            return;
        }
        let Some(workdir) = self.active_workdir() else {
            self.file_tree_preview_content =
                Some("// No active local workspace folder attached to this project.".to_owned());
            return;
        };
        let target = workdir.join(rel_path);
        match std::fs::read(&target) {
            Ok(bytes) => {
                let capped = &bytes[..bytes.len().min(32 * 1024)];
                let text = String::from_utf8_lossy(capped);
                let lines: Vec<&str> = text.lines().take(180).collect();
                let mut joined = lines.join("\n");
                if bytes.len() > 32 * 1024 {
                    joined.push_str("\n// … truncated at 32 KB");
                }
                self.file_tree_preview_content = Some(joined);
            }
            Err(_) => {
                self.file_tree_preview_content = Some(format!(
                    "// Virtual/uncommitted path: {rel_path}\n// Ready to @mention in composer."
                ));
            }
        }
    }

    /// Synchronizes the active thread's `model_id` to an ACP backend's live advertised model
    /// (`currentValue` or first live choice) whenever the active backend is `backend` and the
    /// thread currently holds a stale or non-ACP model ID.
    pub fn sync_active_thread_model_for_acp(&mut self, backend: AgentBackend) {
        if backend == AgentBackend::Native || self.active_agent_backend != backend {
            return;
        }
        let Some(opts) = self.acp_config_options.get(&backend) else {
            return;
        };
        let Some(model_opt) = opts.iter().find(|o| {
            o.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                || o.id.eq_ignore_ascii_case("model")
        }) else {
            return;
        };
        if model_opt.choices.is_empty() {
            return;
        }
        let current_model = self
            .active_thread()
            .map(|t| t.model_id.clone())
            .unwrap_or_default();
        if model_opt.choices.iter().any(|c| c.value == current_model) {
            self.reconcile_active_reasoning_effort();
            return;
        }
        let preferred = model_opt
            .current_value
            .as_deref()
            .filter(|cv| model_opt.choices.iter().any(|c| c.value == *cv))
            .map(str::to_owned)
            .unwrap_or_else(|| model_opt.choices[0].value.clone());
        self.set_active_model_with_close(&preferred, false);
    }

    /// Resolves the model ID recorded onto a newly dispatched turn for `(thread_id, backend)`.
    /// For Native, returns the thread's configured model (or default).
    /// For ACP backends, only returns a model advertised by that backend's live `configOptions`;
    /// never leaks Native's default `claude-sonnet-4-5` onto a Codex/Antigravity/ZCode ACP turn.
    #[must_use]
    pub fn effective_turn_model_id(&self, thread_id: &str, backend: AgentBackend) -> String {
        let raw = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| t.model_id.as_str())
            .unwrap_or("")
            .trim();
        if backend == AgentBackend::Native {
            if raw.is_empty() {
                return self.config.default_model_id.clone();
            }
            return raw.to_owned();
        }
        let live_opts = self.acp_config_options.get(&backend).and_then(|opts| {
            opts.iter().find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            })
        });
        let Some(model_opt) = live_opts else {
            return String::new();
        };
        if !raw.is_empty() && model_opt.choices.iter().any(|c| c.value == raw) {
            return raw.to_owned();
        }
        model_opt
            .current_value
            .as_deref()
            .filter(|cv| model_opt.choices.iter().any(|c| c.value == *cv))
            .map(str::to_owned)
            .or_else(|| model_opt.choices.first().map(|c| c.value.clone()))
            .unwrap_or_default()
    }

    /// Returns the currently resolved active UI locale (`QIOQIO_LANG` / OS locale when `System`).
    #[must_use]
    pub fn active_locale(&self) -> Locale {
        self.config.language.resolve()
    }

    /// Switches UI language preference immediately and persists it silently to `desktop.toml`.
    pub fn set_language(&mut self, pref: LanguagePreference) {
        self.config.language = pref;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the interface font size (`14.0..=20.0`, default `16.0`).
    pub fn set_ui_font_size(&mut self, size: f32) {
        let clamped = if size.is_finite() {
            (size.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX) * 2.0).round() / 2.0
        } else {
            crate::infra::config::UI_FONT_SIZE_DEFAULT
        };
        self.config.font_size_ui = clamped;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the independent code syntax highlighting theme (`Auto` or explicit `tm-themes` entry).
    pub fn set_code_theme(&mut self, pref: CodeThemePreference) {
        self.config.code_theme = pref;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the preferred monospace font family (`None` = auto-detect installed font).
    pub fn set_code_font_family(&mut self, family: Option<String>) {
        self.config.code_font_family = family
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the independent code font size (`11.0..=18.0`, default `13.5px`).
    pub fn set_code_font_size(&mut self, size: f32) {
        let clamped = if size.is_finite() {
            (size.clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX) * 2.0).round() / 2.0
        } else {
            crate::infra::config::CODE_FONT_SIZE_DEFAULT
        };
        self.config.font_size_code = clamped;
        let _ = self.config.save(&self.config_path);
    }

    /// Returns whether `model_id` is pinned in the user's favorite models list.
    #[must_use]
    pub fn is_favorite_model(&self, model_id: &str) -> bool {
        self.config
            .favorite_model_ids
            .iter()
            .any(|id| id == model_id)
    }

    /// Toggles `model_id` inside `config.favorite_model_ids` and persists silently.
    pub fn toggle_favorite_model(&mut self, model_id: &str) -> bool {
        let now_fav = if let Some(pos) = self
            .config
            .favorite_model_ids
            .iter()
            .position(|id| id == model_id)
        {
            self.config.favorite_model_ids.remove(pos);
            false
        } else {
            self.config.favorite_model_ids.push(model_id.to_owned());
            true
        };
        let _ = self.config.save(&self.config_path);
        now_fav
    }

    /// Returns real supported reasoning effort levels for the active thread's `(AgentBackend, model_id)`.
    #[must_use]
    pub fn active_supported_reasoning_efforts(&self) -> Option<ReasoningEffortSupport> {
        let backend = self.active_agent_backend;
        let model_id = self
            .active_thread()
            .map(|t| t.model_id.as_str())
            .unwrap_or_else(|| {
                if backend == AgentBackend::Native {
                    self.config.default_model_id.as_str()
                } else {
                    ""
                }
            });
        let opts = self
            .acp_config_options
            .get(&backend)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        supported_reasoning_efforts(backend, model_id, opts)
    }

    /// Re-validates the active thread's `reasoning_effort` against the currently selected
    /// `(AgentBackend, model_id)` so unsupported efforts are never sent or shown as active.
    pub fn reconcile_active_reasoning_effort(&mut self) {
        let Some(support) = self.active_supported_reasoning_efforts() else {
            return;
        };
        self.update_active_thread(|t| {
            if !support.levels.contains(&t.reasoning_effort) {
                t.reasoning_effort = support.default;
            }
        });
    }

    /// Persists the window close behavior (`Quit` vs `HideToBackground`).
    pub fn set_close_behavior(&mut self, behavior: WindowCloseBehavior) {
        self.config.close_behavior = behavior;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists whether M6 complexity-aware adaptive plugin routing (`QIOQIO_ADAPTIVE_PLUGINS=1`)
    /// is enabled for live Harness turns.
    pub fn set_adaptive_plugin_routing(&mut self, enabled: bool) {
        self.config.adaptive_plugin_routing = enabled;
        let _ = self.config.save(&self.config_path);
    }

    /// Distills the active thread into a reusable local `SKILL.md` under
    /// `<active_workdir>/.qioqio/skills/<slug>/SKILL.md` (or `$QIOQIO_HOME/skills/<slug>/SKILL.md`),
    /// then refreshes `local_skills` so `$<slug>` is immediately available in Composer.
    pub fn distill_active_thread_to_skill(&mut self, raw_name: &str) -> Result<PathBuf, String> {
        let slug: String = raw_name
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches('-')
            .to_owned();
        if slug.is_empty() {
            return Err("Usage: /distill <skill-name> (alphanumeric/hyphens)".to_owned());
        }
        let timeline = self.active_timeline().to_vec();
        if timeline.is_empty() {
            return Err("Active thread is empty; run a conversation before distilling.".to_owned());
        }
        let thread_title = self
            .active_thread()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| slug.clone());
        let desc = format!("Distilled from QioQio thread: {}", thread_title.replace('"', "'"));

        let mut body = format!(
            "---\nname: {slug}\ndescription: \"{desc}\"\n---\n\n# {slug}\n\nDistilled workflow captured from QioQio Desktop thread `{thread_title}`.\n\n## Steps & Verified Findings\n\n"
        );
        for item in &timeline {
            match item {
                TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => {
                    body.push_str("### Task\n");
                    body.push_str(text.trim());
                    body.push_str("\n\n");
                }
                TimelineItem::AssistantTurn { markdown, .. } if !markdown.trim().is_empty() => {
                    body.push_str("### Outcome\n");
                    body.push_str(markdown.trim());
                    body.push_str("\n\n");
                }
                _ => {}
            }
        }

        let base_dir = self
            .active_workdir()
            .map(|wd| wd.join(".qioqio").join("skills"))
            .unwrap_or_else(|| {
                let home = std::env::var("QIOQIO_HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        DesktopConfig::desktop_home_dir()
                            .parent()
                            .map(PathBuf::from)
                            .unwrap_or_else(DesktopConfig::desktop_home_dir)
                    });
                home.join("skills")
            });
        let skill_dir = base_dir.join(&slug);
        std::fs::create_dir_all(&skill_dir)
            .map_err(|e| format!("failed creating {}: {e}", skill_dir.display()))?;
        let skill_path = skill_dir.join("SKILL.md");
        std::fs::write(&skill_path, body)
            .map_err(|e| format!("failed writing {}: {e}", skill_path.display()))?;
        self.refresh_local_skills();
        self.push_toast(
            ToastLevel::Success,
            format!("Distilled ${slug}"),
            Some(skill_path.display().to_string()),
        );
        Ok(skill_path)
    }

    /// Persists whether local `qioqiod` should be auto-started on desktop launch.
    pub fn set_auto_start_daemon(&mut self, enabled: bool) {
        self.config.auto_start_daemon = enabled;
        let _ = self.config.save(&self.config_path);
    }

    /// Returns the persistent per-thread Harness session directory (`<desktop_home>/sessions/<tid>`).
    #[must_use]
    pub fn active_thread_session_dir(&self) -> Option<PathBuf> {
        let tid = self.active_thread_id.as_deref()?;
        let safe_tid: String = tid
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        Some(
            DesktopConfig::desktop_home_dir()
                .join("sessions")
                .join(if safe_tid.is_empty() {
                    "default"
                } else {
                    &safe_tid
                }),
        )
    }

    /// Reads real event-tree history from the active thread's `events.jsonl`, if present.
    #[must_use]
    pub fn active_thread_session_events(&self) -> Vec<SessionEventSummary> {
        self.active_thread_session_dir()
            .map(|dir| load_thread_session_events(&dir))
            .unwrap_or_default()
    }

    /// Reads real `BlackboardStore` entries from the active workspace or session directory.
    #[must_use]
    pub fn active_blackboard_entries(&self) -> Vec<BlackboardEntrySummary> {
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        load_workspace_blackboard_entries(wd.as_deref(), sd.as_deref())
    }

    /// Re-scans local `SKILL.md` files under the active workspace and `$QIOQIO_HOME/skills`.
    pub fn refresh_local_skills(&mut self) {
        let wd = self.active_workdir();
        self.local_skills = discover_local_skills(wd.as_deref());
        self.recent_git_commits = wd
            .as_deref()
            .map(|d| git_recent_commits(d, 10))
            .unwrap_or_default();
    }

    /// Appends a `key=value` (or free-form note) entry into the workspace/session `blackboard.jsonl`.
    pub fn add_blackboard_note(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let (key, val) = if let Some((k, v)) = trimmed.split_once('=') {
            (k.trim().to_owned(), v.trim().to_owned())
        } else {
            let stamp = Utc::now().format("%H%M%S");
            (format!("note/{stamp}"), trimmed.to_owned())
        };
        let wd = self.active_workdir();
        let sd = self.active_thread_session_dir();
        match append_workspace_blackboard_entry(wd.as_deref(), sd.as_deref(), &key, &val) {
            Ok(_) => {
                self.push_toast(
                    ToastLevel::Success,
                    format!("Blackboard updated: {key}"),
                    Some(val),
                );
                true
            }
            Err(err) => {
                self.push_toast(ToastLevel::Warning, "Blackboard write failed", Some(err));
                false
            }
        }
    }

    /// Creates a real new local Git repository under `$QIOQIO_HOME/projects/<name>` (or
    /// `~/qioqio-projects/<name>`) and opens it directly in the workspace.
    pub fn create_new_git_project(&mut self, raw_name: &str) {
        let base_dir = std::env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|h| PathBuf::from(h).join("qioqio-projects"))
            .unwrap_or_else(|| DesktopConfig::desktop_home_dir().join("projects"));
        match git_init_new_project(&base_dir, raw_name) {
            Ok(dir) => {
                self.add_project_from_path(&dir);
            }
            Err(err) => {
                self.push_toast(
                    ToastLevel::Error,
                    "Failed creating Git project",
                    Some(err),
                );
            }
        }
    }

    /// Saves a remote daemon WebSocket target (never writes plaintext tokens into `desktop.toml`).
    pub fn add_remote_daemon_profile(&mut self, name: String, ws_url: String) -> bool {
        let trimmed_url = ws_url.trim().to_owned();
        if !trimmed_url.starts_with("ws://") && !trimmed_url.starts_with("wss://") {
            self.push_toast(
                ToastLevel::Warning,
                "Invalid WebSocket URL",
                Some("Expected ws://... or wss://...".into()),
            );
            return false;
        }
        let clean_name = if name.trim().is_empty() {
            trimmed_url.clone()
        } else {
            name.trim().to_owned()
        };
        if let Some(existing) = self
            .config
            .remote_daemons
            .iter_mut()
            .find(|r| r.ws_url == trimmed_url)
        {
            existing.name = clean_name;
        } else {
            self.config.remote_daemons.push(RemoteDaemonProfile {
                name: clean_name,
                ws_url: trimmed_url,
                token_env_var: None,
            });
        }
        let _ = self.config.save(&self.config_path);
        true
    }

    /// Removes a saved remote daemon profile by index and persists `desktop.toml`.
    pub fn remove_remote_daemon_profile(&mut self, idx: usize) {
        if idx < self.config.remote_daemons.len() {
            self.config.remote_daemons.remove(idx);
            let _ = self.config.save(&self.config_path);
        }
    }

    /// Rewinds the active thread's persistent `JsonlTreeEventLog` head to `event_id`.
    pub fn rewind_active_thread_to_event(&mut self, event_id: &str) -> bool {
        let Some(dir) = self.active_thread_session_dir() else {
            return false;
        };
        match rollback_thread_session_to(&self.runtime, &dir, event_id) {
            Ok(()) => {
                self.push_toast(
                    ToastLevel::Success,
                    "Session Tree Rewound",
                    Some(format!("Head moved to event {event_id}")),
                );
                true
            }
            Err(err) => {
                self.push_toast(ToastLevel::Error, "Session Rewind Failed", Some(err));
                false
            }
        }
    }

    /// Returns dynamically discovered ACP model choices for the currently active backend, if any.
    #[must_use]
    pub fn dynamic_acp_models_for_active_backend(&self) -> Vec<AcpConfigChoice> {
        let Some(opts) = self.acp_config_options.get(&self.active_agent_backend) else {
            return Vec::new();
        };
        opts.iter()
            .find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            })
            .map(|o| o.choices.clone())
            .unwrap_or_default()
    }

    pub fn select_thread(&mut self, thread_id: &str) {
        if self.threads.iter().any(|t| t.id == thread_id) {
            self.active_thread_id = Some(thread_id.to_string());
            self.primary_mode = PrimaryMode::Workspace;
            self.page_nav_stack.clear();
            if self.nav_history.get(self.nav_index).map(String::as_str) != Some(thread_id) {
                if self.nav_index + 1 < self.nav_history.len() {
                    self.nav_history.truncate(self.nav_index + 1);
                }
                self.nav_history.push(thread_id.to_string());
                self.nav_index = self.nav_history.len().saturating_sub(1);
            }
            if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                t.unread = false;
                let _ = self.db.upsert_thread(t);
            }
            self.active_agent_backend = self.thread_agent_backend(thread_id);
            self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
            self.focused_timeline_item_id = None;
            self.timeline_scrolled_up = false;
            self.pending_scroll_to_bottom = true;
            self.pending_restore_scroll_y = None;
            self.sync_terminal_cwd_to_active_project();
            self.refresh_local_skills();
            self.refresh_db_stats();
        }
    }

    /// Pushes current UI location & ephemeral picker/scroll context before navigating to a
    /// secondary page (`Resources`, `Integrations`, `Settings`) without interrupting live runs.
    pub fn navigate_to_mode(
        &mut self,
        mode: PrimaryMode,
        timeline_scroll_offset_y: f32,
        restore_model_picker: bool,
    ) {
        let already_there = self.primary_mode == mode && !restore_model_picker;
        if !already_there {
            self.page_nav_stack.push(NavSnapshot {
                primary_mode: self.primary_mode,
                resources_tab: self.resources_tab,
                integrations_tab: self.integrations_tab,
                settings_tab: self.settings_tab,
                active_thread_id: self.active_thread_id.clone(),
                timeline_scroll_offset_y,
                restore_model_picker,
                model_picker_provider: self.model_picker_provider.clone(),
                model_picker_query: self.model_picker_query.clone(),
            });
            if self.page_nav_stack.len() > 24 {
                self.page_nav_stack.remove(0);
            }
        }
        self.model_picker_open = false;
        self.composer_popup = None;
        self.primary_mode = mode;
    }

    /// Navigates back to the previous page snapshot, preserving draft, model filter, scroll position,
    /// and active runtime/thread without mutating config or interrupting running tasks.
    pub fn navigate_page_back(&mut self) -> Option<NavSnapshot> {
        let snap = self.page_nav_stack.pop()?;
        self.primary_mode = snap.primary_mode;
        self.resources_tab = snap.resources_tab;
        self.integrations_tab = snap.integrations_tab;
        self.settings_tab = snap.settings_tab;
        if let Some(ref tid) = snap.active_thread_id
            && self.threads.iter().any(|t| t.id == *tid)
        {
            self.active_thread_id = Some(tid.clone());
            self.active_agent_backend = self.thread_agent_backend(tid);
        }
        self.model_picker_provider = snap.model_picker_provider.clone();
        self.model_picker_query = snap.model_picker_query.clone();
        if snap.restore_model_picker && self.primary_mode == PrimaryMode::Workspace {
            self.model_picker_open = true;
            self.model_picker_focus_index = None;
        }
        if self.primary_mode == PrimaryMode::Workspace {
            self.pending_restore_scroll_y = Some(snap.timeline_scroll_offset_y);
        }
        Some(snap)
    }

    /// Returns the effective on-disk working directory for the active thread:
    /// prefers an existing isolated Git Worktree directory when Worktree mode is active,
    /// falling back to the active project's root directory.
    #[must_use]
    pub fn active_workdir(&self) -> Option<PathBuf> {
        let project_root = self
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path));
        if let Some(WorkspaceStrategy::Worktree { path, .. }) =
            self.active_thread().map(|t| &t.workspace_strategy)
        {
            if let Some(abs) = resolve_existing_dir(path) {
                return Some(abs);
            }
            if let Some(ref root) = project_root {
                let joined = root.join(path);
                if joined.is_dir() {
                    return Some(joined);
                }
            }
        }
        project_root
    }

    fn sync_terminal_cwd_to_active_project(&mut self) {
        if let Some(dir) = self.active_workdir()
            && let Some(term) = self.terminals.get_mut(self.active_terminal_idx)
        {
            let dir_str = dir.display().to_string();
            if term.cwd != dir_str {
                term.set_cwd(dir_str);
            }
        }
    }

    pub fn apply_git_snapshot(&mut self, thread_id: &str, snap: WorkspaceGitSnapshot) {
        if !snap.is_git_repo {
            return;
        }
        let proj_id = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| t.project_id.clone());
        if let Some(pid) = proj_id
            && let Some(p) = self.projects.iter_mut().find(|p| p.id == pid)
        {
            p.default_branch = snap.branch.clone();
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.diff_added = snap.total_added;
            t.diff_removed = snap.total_removed;
            let _ = self.db.upsert_thread(t);
        }
        let keep_sel = self.selected_diff_file_id.as_deref().and_then(|sel| {
            snap.files
                .iter()
                .find(|f| f.id == sel)
                .map(|f| f.id.clone())
        });
        let first_id = snap.files.first().map(|f| f.id.clone());
        self.diffs.insert(thread_id.to_owned(), snap.files);
        if self.active_thread_id.as_deref() == Some(thread_id) {
            self.selected_diff_file_id = keep_sel.or(first_id);
        }
    }

    pub fn can_navigate_back(&self) -> bool {
        self.nav_index > 0
    }

    pub fn can_navigate_forward(&self) -> bool {
        self.nav_index + 1 < self.nav_history.len()
    }

    pub fn navigate_back(&mut self) {
        if !self.page_nav_stack.is_empty() {
            self.navigate_page_back();
            return;
        }
        if self.nav_index > 0 {
            self.nav_index -= 1;
            if let Some(id) = self.nav_history.get(self.nav_index).cloned() {
                self.primary_mode = PrimaryMode::Workspace;
                self.active_thread_id = Some(id.clone());
                self.active_agent_backend = self.thread_agent_backend(&id);
                self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
                self.sync_terminal_cwd_to_active_project();
                self.refresh_local_skills();
            }
        }
    }

    pub fn navigate_forward(&mut self) {
        if self.nav_index + 1 < self.nav_history.len() {
            self.nav_index += 1;
            if let Some(id) = self.nav_history.get(self.nav_index).cloned() {
                self.primary_mode = PrimaryMode::Workspace;
                self.active_thread_id = Some(id.clone());
                self.active_agent_backend = self.thread_agent_backend(&id);
                self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
                self.sync_terminal_cwd_to_active_project();
                self.refresh_local_skills();
            }
        }
    }

    pub fn add_project_from_path(&mut self, path: &std::path::Path) {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let root_str = canonical.display().to_string();
        let name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("local-project")
            .to_string();
        let detected_branch = detect_git_branch(&canonical).unwrap_or_else(|| "main".into());

        let proj_id = if let Some(existing) =
            self.projects.iter_mut().find(|p| p.root_path == root_str)
        {
            existing.default_branch = detected_branch.clone();
            existing.collapsed = false;
            existing.id.clone()
        } else {
            let id = format!("proj-{}", &Uuid::new_v4().to_string()[..8]);
            self.projects.push(Project {
                id: id.clone(),
                name: name.clone(),
                root_path: root_str.clone(),
                default_branch: detected_branch.clone(),
                git_remote: format!("origin/{detected_branch}"),
                collapsed: false,
            });
            id
        };

        let tid = self.create_thread(Some(proj_id), Some("New thread".into()));
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.workspace_strategy = WorkspaceStrategy::Local;
            let _ = self.db.upsert_thread(t);
        }

        // Re-initialize active terminal inside the real local directory so `live shell` is ready immediately.
        if let Some(slot) = self.terminals.get_mut(self.active_terminal_idx) {
            *slot = EmbeddedTerminal::new(
                slot.id.clone(),
                format!("sh · {name}"),
                root_str.clone(),
            );
        }

        let snap = inspect_workspace_git(&canonical);
        self.apply_git_snapshot(&tid, snap);
        self.refresh_local_skills();

        let _ = self.db.seed_snapshot(&self.current_snapshot());
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Success,
            format!("Opened project `{name}`"),
            Some(root_str),
        );
    }

    pub fn toggle_onboarding_agent(&mut self, agent_name: &str) {
        if let Some(pos) = self
            .onboarding_enabled_agents
            .iter()
            .position(|a| a == agent_name)
        {
            self.onboarding_enabled_agents.remove(pos);
        } else {
            self.onboarding_enabled_agents.push(agent_name.to_string());
        }
    }

    fn is_default_draft_title(title: &str) -> bool {
        matches!(title, "New thread" | "New agent thread")
    }

    fn is_empty_draft_thread(&self, thread: &Thread) -> bool {
        Self::is_default_draft_title(&thread.title)
            && thread.status == SessionStatus::Idle
            && !thread.pinned
            && self.timelines.get(&thread.id).is_none_or(Vec::is_empty)
            && thread.diff_added == 0
            && thread.diff_removed == 0
    }

    fn deduplicate_empty_draft_threads(&mut self) {
        let draft_ids: Vec<ThreadId> = self
            .threads
            .iter()
            .filter(|t| self.is_empty_draft_thread(t))
            .map(|t| t.id.clone())
            .collect();

        if draft_ids.is_empty() {
            return;
        }

        let keep_id = self
            .active_thread_id
            .as_ref()
            .filter(|active| draft_ids.iter().any(|id| id == *active))
            .cloned()
            .unwrap_or_else(|| draft_ids[0].clone());

        let mut changed = false;
        for dup_id in draft_ids {
            if dup_id == keep_id {
                continue;
            }
            self.threads.retain(|t| t.id != dup_id);
            self.timelines.remove(&dup_id);
            self.diffs.remove(&dup_id);
            self.queued_messages.remove(&dup_id);
            let _ = self.db.delete_thread(&dup_id);
            changed = true;
        }

        if let Some(kept) = self.threads.iter_mut().find(|t| t.id == keep_id)
            && kept.title != "New thread"
        {
            kept.title = "New thread".to_string();
            let _ = self.db.upsert_thread(kept);
            changed = true;
        }

        if changed {
            self.refresh_db_stats();
        }
    }

    pub fn create_thread(&mut self, project_id: Option<String>, title: Option<String>) -> ThreadId {
        let is_draft_request = title.as_deref().is_none_or(Self::is_default_draft_title);

        if is_draft_request
            && let Some(existing_id) = self
                .threads
                .iter()
                .find(|t| self.is_empty_draft_thread(t))
                .map(|t| t.id.clone())
        {
            let target_proj_id = project_id.clone();
            if let Some(t) = self.threads.iter_mut().find(|t| t.id == existing_id) {
                if let Some(pid) = target_proj_id {
                    t.project_id = pid;
                }
                t.title = "New thread".to_string();
                t.updated_at = "just now".to_string();
                t.last_activity_ms = Utc::now().timestamp_millis();
                let proj_to_expand = t.project_id.clone();
                let _ = self.db.upsert_thread(t);
                if let Some(proj) = self.projects.iter_mut().find(|p| p.id == proj_to_expand) {
                    proj.collapsed = false;
                }
            }
            self.select_thread(&existing_id);
            tracing::info!(thread_id = %existing_id, "reused existing empty draft thread");
            return existing_id;
        }

        let proj_id = project_id
            .or_else(|| self.active_thread().map(|t| t.project_id.clone()))
            .or_else(|| self.projects.first().map(|p| p.id.clone()))
            .unwrap_or_else(|| "proj-qioqio".to_string());

        let id = format!("th-{}", &Uuid::new_v4().to_string()[..8]);
        let slug = &id[3..];
        let initial_model_id = if self.active_agent_backend == AgentBackend::Native {
            self.config.default_model_id.clone()
        } else {
            self.effective_turn_model_id(&id, self.active_agent_backend)
        };
        let thread = Thread {
            id: id.clone(),
            project_id: proj_id,
            title: title.unwrap_or_else(|| "New thread".to_string()),
            pinned: false,
            status: SessionStatus::Idle,
            work_mode: self.config.default_work_mode,
            workspace_strategy: WorkspaceStrategy::Worktree {
                branch: format!("{}{slug}", self.config.worktree_prefix),
                path: format!(".worktrees/{slug}"),
            },
            model_id: initial_model_id,
            agent_backend: self.active_agent_backend,
            reasoning_effort: self.config.default_reasoning_effort,
            context_used_tokens: 4_200,
            context_limit_tokens: 200_000,
            diff_added: 0,
            diff_removed: 0,
            updated_at: "just now".to_string(),
            last_activity_ms: Utc::now().timestamp_millis(),
            pinned_at_ms: 0,
            unread: false,
        };
        let _ = self.db.upsert_thread(&thread);
        if let Some(proj) = self.projects.iter_mut().find(|p| p.id == thread.project_id) {
            proj.collapsed = false;
        }
        self.threads.insert(0, thread);
        self.timelines.insert(id.clone(), Vec::new());
        self.diffs.insert(id.clone(), Vec::new());
        self.thread_backends
            .insert(id.clone(), self.active_agent_backend);
        self.select_thread(&id);
        tracing::info!(thread_id = %id, "created new thread");
        id
    }

    pub fn toggle_pin_thread(&mut self, thread_id: &str) {
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.pinned = !t.pinned;
            t.pinned_at_ms = if t.pinned {
                Utc::now().timestamp_millis()
            } else {
                0
            };
            let _ = self.db.upsert_thread(t);
            self.refresh_db_stats();
        }
    }

    /// Returns the actual Agent Runtime bound to `thread_id` (never derived from `model_id`).
    #[must_use]
    pub fn thread_agent_backend(&self, thread_id: &str) -> AgentBackend {
        if let Some(&backend) = self.thread_backends.get(thread_id) {
            return backend;
        }
        self.threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| t.agent_backend)
            .unwrap_or_default()
    }

    /// Binds `thread_id` to `backend` across in-memory map, `Thread`, and SQLite persistence.
    pub fn set_thread_agent_backend(&mut self, thread_id: &str, backend: AgentBackend) {
        self.thread_backends.insert(thread_id.to_owned(), backend);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id)
            && t.agent_backend != backend
        {
            t.agent_backend = backend;
            let _ = self.db.upsert_thread(t);
        }
    }

    pub fn delete_thread(&mut self, thread_id: &str) {
        self.threads.retain(|t| t.id != thread_id);
        self.timelines.remove(thread_id);
        self.diffs.remove(thread_id);
        self.queued_messages.remove(thread_id);
        self.thread_backends.remove(thread_id);
        self.nav_history.retain(|id| id != thread_id);
        if self.nav_index >= self.nav_history.len() {
            self.nav_index = self.nav_history.len().saturating_sub(1);
        }
        for snap in &mut self.page_nav_stack {
            if snap.active_thread_id.as_deref() == Some(thread_id) {
                snap.active_thread_id = None;
            }
        }
        let _ = self.db.delete_thread(thread_id);
        if self.active_thread_id.as_deref() == Some(thread_id) {
            self.active_thread_id = self.threads.first().map(|t| t.id.clone());
            if let Some(ref next_id) = self.active_thread_id {
                self.active_agent_backend = self.thread_agent_backend(next_id);
            }
        }
        self.refresh_db_stats();
    }

    pub fn toggle_project_collapsed(&mut self, project_id: &str) {
        if let Some(p) = self.projects.iter_mut().find(|p| p.id == project_id) {
            p.collapsed = !p.collapsed;
            let _ = self.db.upsert_project(p);
        }
    }

    /// Removes a project and its sessions cleanly (refusing if any session in the project is active).
    pub fn remove_project(&mut self, project_id: &str) -> Result<(), String> {
        if self.projects.len() <= 1 {
            return Err("At least one project must remain in the workspace".to_owned());
        }
        if self
            .threads
            .iter()
            .any(|t| t.project_id == project_id && t.status.is_active_work())
        {
            return Err("Stop active sessions in this project before removing it".to_owned());
        }
        let removed_ids: Vec<ThreadId> = self
            .threads
            .iter()
            .filter(|t| t.project_id == project_id)
            .map(|t| t.id.clone())
            .collect();
        for tid in removed_ids {
            self.delete_thread(&tid);
        }
        self.projects.retain(|p| p.id != project_id);
        if self.sidebar_project_filter.as_deref() == Some(project_id) {
            self.sidebar_project_filter = None;
        }
        let _ = self.db.delete_project(project_id);
        self.refresh_db_stats();
        Ok(())
    }

    pub fn add_mock_project(&mut self) {
        let idx = self.projects.len() + 1;
        let id = format!("proj-custom-{idx}");
        let name = format!("service-repo-{idx}");
        self.projects.push(Project {
            id: id.clone(),
            name: name.clone(),
            root_path: format!("~/workspace/{name}"),
            default_branch: "main".into(),
            git_remote: "origin/main".into(),
            collapsed: false,
        });
        let _ = self.db.seed_snapshot(&self.current_snapshot());
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Success,
            format!("Added project `{name}`"),
            Some("Mock repository attached to sidebar".into()),
        );
    }

    fn update_active_thread(&mut self, f: impl FnOnce(&mut Thread)) {
        if let Some(id) = self.active_thread_id.as_deref()
            && let Some(t) = self.threads.iter_mut().find(|t| t.id == id)
        {
            f(t);
            let _ = self.db.upsert_thread(t);
        }
    }

    pub fn set_active_status(&mut self, status: SessionStatus) {
        self.update_active_thread(|t| t.status = status);
        self.refresh_db_stats();
    }

    pub fn set_active_work_mode(&mut self, mode: WorkMode) {
        self.update_active_thread(|t| t.work_mode = mode);
        self.refresh_db_stats();
    }

    pub fn cycle_work_mode(&mut self) {
        self.update_active_thread(|t| t.work_mode = t.work_mode.next());
        self.refresh_db_stats();
    }

    pub fn set_active_model(&mut self, model_id: &str) {
        self.set_active_model_with_close(model_id, true);
    }

    fn set_active_model_with_close(&mut self, model_id: &str, close_picker: bool) {
        let limit = catalog_models()
            .into_iter()
            .find(|m| m.id == model_id)
            .map(|m| m.context_limit)
            .unwrap_or(200_000);
        let model_owned = model_id.to_string();
        self.update_active_thread(|t| {
            t.model_id = model_owned;
            t.context_limit_tokens = limit;
        });
        self.reconcile_active_reasoning_effort();
        if close_picker {
            self.model_picker_open = false;
            self.model_picker_focus_index = None;
        }
        self.refresh_db_stats();
    }

    pub fn set_active_reasoning_effort(&mut self, effort: ReasoningEffort) {
        self.update_active_thread(|t| t.reasoning_effort = effort);
    }

    pub fn cycle_reasoning_effort(&mut self) {
        self.update_active_thread(|t| t.reasoning_effort = t.reasoning_effort.next());
    }

    pub fn toggle_workspace_strategy(&mut self) {
        let prefix = self.config.worktree_prefix.clone();
        self.update_active_thread(|t| {
            t.workspace_strategy = match &t.workspace_strategy {
                WorkspaceStrategy::Local => WorkspaceStrategy::Worktree {
                    branch: format!("{prefix}{}", &t.id[..t.id.len().min(8)]),
                    path: format!(".worktrees/{}", t.id),
                },
                WorkspaceStrategy::Worktree { .. } => WorkspaceStrategy::Local,
            };
        });
    }

    pub fn set_context_usage_percent(&mut self, percent: u8) {
        let clamped = percent.min(100);
        self.update_active_thread(|t| {
            t.context_used_tokens = (t.context_limit_tokens * clamped as u64) / 100;
        });
    }

    pub fn set_theme_mode(&mut self, mode: ThemePreference) {
        self.config.theme_mode = mode;
        let _ = self.config.save(&self.config_path);
    }

    pub fn toggle_theme(&mut self) {
        self.config.theme_mode = self.config.theme_mode.toggle();
        let _ = self.config.save(&self.config_path);
    }

    pub fn toggle_density(&mut self) {
        self.config.density = self.config.density.toggle();
        let _ = self.config.save(&self.config_path);
    }

    pub fn set_auto_checkpoint(&mut self, enabled: bool) {
        self.config.auto_checkpoint = enabled;
        let _ = self.config.save(&self.config_path);
    }

    pub fn set_show_developer_tools(&mut self, enabled: bool) {
        self.config.show_developer_tools = enabled;
        if !enabled && self.right_dock_tab == RightDockTab::DevPanel {
            self.right_dock_open = false;
        }
        let _ = self.config.save(&self.config_path);
    }

    /// Returns `true` when developer / mock tools are explicitly enabled (Dev Panel mock toggle,
    /// Settings → Advanced "Show Developer Panel controls", or `QIOQIO_DEV_MOCK=1`).
    #[must_use]
    pub fn is_dev_mode(&self) -> bool {
        self.dev_mock_mode
            || self.config.show_developer_tools
            || DesktopConfig::dev_mock_enabled()
    }

    pub fn toggle_right_dock(&mut self, tab: RightDockTab) {
        if self.right_dock_open && self.right_dock_tab == tab {
            self.right_dock_open = false;
        } else {
            self.right_dock_open = true;
            self.right_dock_tab = tab;
        }
    }

    pub fn toggle_thinking_expanded(&mut self, item_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AssistantTurn {
                    id,
                    thinking: Some(tb),
                    ..
                } = item
                    && id == item_id
                {
                    tb.expanded = !tb.expanded;
                }
            }
        }
    }

    pub fn toggle_handoff_expanded(&mut self, item_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::SessionHandoff { id, expanded, .. } = item
                    && id == item_id
                {
                    *expanded = !*expanded;
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
    }

    pub fn toggle_work_log_collapsed(&mut self, turn_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AssistantTurn {
                    id,
                    work_log_collapsed,
                    ..
                } = item
                    && id == turn_id
                {
                    *work_log_collapsed = !*work_log_collapsed;
                }
            }
        }
    }

    pub fn toggle_work_log_entry_expanded(&mut self, turn_id: &str, entry_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                    && id == turn_id
                {
                    for entry in work_log {
                        if entry.id == entry_id {
                            entry.expanded = !entry.expanded;
                        }
                    }
                }
            }
        }
    }

    pub fn resolve_approval(&mut self, card_id: &str, decision: ApprovalDecision) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::ApprovalCard { id, resolution, .. } = item
                    && id == card_id
                {
                    *resolution = Some(decision);
                }
            }
        }
        let next_status = match decision {
            ApprovalDecision::Deny => SessionStatus::Idle,
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowSession => {
                SessionStatus::Completed
            }
        };
        if let Some(bridge) = &self.active_harness_bridge {
            let approved = !matches!(decision, ApprovalDecision::Deny);
            let _ = bridge.resolve_hitl(card_id, approved, Some(decision.label().to_owned()));
        }
        self.set_active_status(next_status);
        self.push_toast(
            match decision {
                ApprovalDecision::Deny => ToastLevel::Warning,
                _ => ToastLevel::Success,
            },
            format!("Approval: {}", decision.label()),
            None,
        );
    }

    pub fn toggle_ask_user_option(&mut self, card_id: &str, option_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AskUserCard {
                    id,
                    multi_select,
                    selected_ids,
                    submitted,
                    ..
                } = item
                    && id == card_id
                    && !*submitted
                {
                    if *multi_select {
                        if let Some(pos) = selected_ids.iter().position(|x| x == option_id) {
                            selected_ids.remove(pos);
                        } else {
                            selected_ids.push(option_id.to_string());
                        }
                    } else {
                        selected_ids.clear();
                        selected_ids.push(option_id.to_string());
                    }
                }
            }
        }
    }

    pub fn submit_ask_user(&mut self, card_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AskUserCard { id, submitted, .. } = item
                    && id == card_id
                {
                    *submitted = true;
                }
            }
        }
        self.set_active_status(SessionStatus::Completed);
        self.push_toast(ToastLevel::Success, "Submitted answer to agent", None);
    }

    pub fn resolve_plan(&mut self, card_id: &str, approve: bool) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::ProposedPlanCard {
                    id, status, steps, ..
                } = item
                    && id == card_id
                {
                    if approve {
                        *status = PlanStatus::Approved;
                        for step in steps {
                            step.completed = true;
                        }
                    } else {
                        *status = PlanStatus::Rejected;
                    }
                }
            }
        }
        if approve {
            self.set_active_work_mode(WorkMode::Act);
            self.set_active_status(SessionStatus::Completed);
            self.push_toast(
                ToastLevel::Success,
                "Plan approved — switched to Act mode",
                None,
            );
        } else {
            self.set_active_status(SessionStatus::Idle);
            self.push_toast(ToastLevel::Info, "Requested plan revision", None);
        }
    }

    /// Forks the active thread up through `item_id` into a brand-new branch thread and switches to it.
    pub fn fork_thread_at_item(&mut self, item_id: &str) -> Option<String> {
        let src_tid = self.active_thread_id.clone()?;
        let src_thread = self.threads.iter().find(|t| t.id == src_tid)?.clone();
        let src_items = self.timelines.get(&src_tid)?.clone();
        let cut_idx = src_items.iter().position(|item| item.id() == item_id)?;
        let forked_items = src_items[..=cut_idx].to_vec();
        let new_tid = format!("th-fork-{}", &Uuid::new_v4().to_string()[..8]);
        let title = if src_thread.title.starts_with("Fork · ") {
            src_thread.title.clone()
        } else {
            format!("Fork · {}", src_thread.title)
        };
        let mut forked = src_thread;
        forked.id = new_tid.clone();
        forked.title = title;
        forked.status = SessionStatus::Idle;
        forked.pinned = false;
        forked.pinned_at_ms = 0;
        forked.unread = false;
        forked.updated_at = Utc::now().format("%H:%M").to_string();
        forked.last_activity_ms = Utc::now().timestamp_millis();

        let parent_backend = self.thread_agent_backend(&src_tid);
        forked.agent_backend = parent_backend;
        let _ = self.db.upsert_thread(&forked);
        self.threads.insert(0, forked);
        self.timelines.insert(new_tid.clone(), forked_items);
        self.thread_backends.insert(new_tid.clone(), parent_backend);
        self.select_thread(&new_tid);
        self.push_toast(
            ToastLevel::Success,
            "Forked thread",
            Some("Branched conversation from selected reply".to_owned()),
        );
        Some(new_tid)
    }

    /// Returns true if the currently active thread already contains conversation messages.
    #[must_use]
    pub fn active_thread_has_messages(&self) -> bool {
        self.active_timeline().iter().any(|item| {
            matches!(
                item,
                TimelineItem::UserMessage { .. }
                    | TimelineItem::SessionHandoff { .. }
                    | TimelineItem::AssistantTurn { .. }
            )
        })
    }

    /// Requests switching execution agent to `target`.
    /// - If the active thread is empty (no messages yet), switches immediately and returns `true`.
    /// - If the active thread already has conversation messages, does NOT mutate the active session's
    ///   agent; instead populates `pending_agent_switch` so the UI opens the secondary confirmation
    ///   dialog explaining that switching starts a new session with auto-compressed context.
    pub fn request_agent_backend_switch(&mut self, target: AgentBackend) -> bool {
        if target == self.active_agent_backend {
            self.pending_agent_switch = None;
            return true;
        }
        if !self.active_thread_has_messages() {
            self.active_agent_backend = target;
            if let Some(tid) = self.active_thread_id.clone() {
                self.set_thread_agent_backend(&tid, target);
                let resolved_model = self.effective_turn_model_id(&tid, target);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                    && t.model_id != resolved_model
                {
                    t.model_id = resolved_model;
                    let _ = self.db.upsert_thread(t);
                }
            }
            if target != AgentBackend::Native {
                self.model_picker_provider = None;
                self.sync_active_thread_model_for_acp(target);
            } else {
                self.reconcile_active_reasoning_effort();
            }
            self.pending_agent_switch = None;
            self.push_toast(
                ToastLevel::Info,
                format!("Agent -> {}", target.display_name()),
                None,
            );
            return true;
        }

        let Some(src_tid) = self.active_thread_id.clone() else {
            self.active_agent_backend = target;
            if target != AgentBackend::Native {
                self.model_picker_provider = None;
                self.sync_active_thread_model_for_acp(target);
            }
            return true;
        };
        let src_title = self
            .active_thread()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "Current session".to_owned());
        let timeline = self.active_timeline();
        let mut message_count = 0usize;
        let mut turn_count = 0usize;
        for item in timeline {
            match item {
                TimelineItem::UserMessage { .. } => {
                    message_count += 1;
                    turn_count += 1;
                }
                TimelineItem::AssistantTurn { .. } => {
                    message_count += 1;
                }
                _ => {}
            }
        }
        let preview_summary =
            self.build_session_handoff_prompt(&src_tid, self.active_agent_backend, target);
        self.pending_agent_switch = Some(PendingAgentSwitch {
            from_backend: self.active_agent_backend,
            to_backend: target,
            source_thread_id: src_tid,
            source_title: src_title,
            message_count,
            turn_count,
            preview_summary,
        });
        false
    }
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

impl DesktopStore {
    /// Resolves `(--provider, --model)` and optional `qioqiod` `/v1` proxy env overrides for a
    /// Native (`QioQio`) `qioqio-harness` turn.
    ///
    /// When `qioqiod` is connected with a valid loopback control token and holds ready Keychain
    /// providers or OAuth subscriptions (and no explicit direct API key override was injected via
    /// `live_turn_env_overrides`), routes `qioqio-harness` through `qioqiod`'s CLIProxyAPI-style
    /// `/v1/messages` (for Anthropic-protocol providers / `claude_oauth`) or `/v1/chat/completions`
    /// (for OpenAI-compat providers / Codex OAuth subscriptions). Raw provider secrets never leave
    /// `qioqiod`.
    #[must_use]
    pub fn resolve_native_harness_route(&self, raw_model_id: &str) -> NativeHarnessRoute {
        let has_explicit_direct_key = self.live_turn_env_overrides.iter().any(|(k, v)| {
            !v.trim().is_empty()
                && matches!(
                    k.as_str(),
                    "OPENROUTER_API_KEY"
                        | "OPENAI_API_KEY"
                        | "ANTHROPIC_API_KEY"
                        | "ANTHROPIC_AUTH_TOKEN"
                        | "DEEPSEEK_API_KEY"
                        | "GEMINI_API_KEY"
                        | "ZHIPU_API_KEY"
                )
        });
        if has_explicit_direct_key {
            let (provider, model_id) = self.resolve_native_provider_and_model(raw_model_id);
            return NativeHarnessRoute {
                provider,
                model_id,
                extra_env: Vec::new(),
            };
        }

        if let Some(gw) = self.http_client.gateway_config()
            && let Some(token) = gw
                .bearer_token
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
        {
            let base = gw.base_url.trim().trim_end_matches('/').to_owned();
            let token_owned = token.to_owned();

            let is_ready_provider = |p: &GatewayProviderSummary| {
                p.enabled
                    && !p.health.eq_ignore_ascii_case("down")
                    && (p.key_stored || p.is_local())
            };
            let is_ready_subscription = |s: &qioqio_contract::api::SubscriptionAccount| {
                s.enabled
                    && s.token_stored
                    && matches!(
                        s.auth_status,
                        qioqio_contract::api::SubscriptionAuthStatus::Active
                            | qioqio_contract::api::SubscriptionAuthStatus::Expiring
                            | qioqio_contract::api::SubscriptionAuthStatus::Expired
                    )
            };

            let route_anthropic = |model: String| NativeHarnessRoute {
                provider: Some("anthropic".to_owned()),
                model_id: Some(model),
                extra_env: vec![
                    ("ANTHROPIC_BASE_URL".to_owned(), base.clone()),
                    ("ANTHROPIC_API_KEY".to_owned(), token_owned.clone()),
                ],
            };
            let route_openai = |model: String| NativeHarnessRoute {
                provider: Some("openai".to_owned()),
                model_id: Some(model),
                extra_env: vec![
                    ("OPENAI_BASE_URL".to_owned(), format!("{base}/v1")),
                    ("OPENAI_API_KEY".to_owned(), token_owned.clone()),
                ],
            };
            let route_for_provider = |p: &GatewayProviderSummary, model: String| {
                if p.protocol.eq_ignore_ascii_case("anthropic") {
                    route_anthropic(model)
                } else {
                    route_openai(model)
                }
            };
            let route_for_subscription =
                |s: &qioqio_contract::api::SubscriptionAccount, model: String| {
                    if s.adapter_id == "claude_oauth" {
                        route_anthropic(model)
                    } else {
                        route_openai(model)
                    }
                };

            let has_ready_gw = self.live_providers.iter().any(is_ready_provider)
                || self.live_subscriptions.iter().any(is_ready_subscription);

            if has_ready_gw {
                // 1. Exact model match in Gateway catalog -> ready provider
                if let Some(cat) = self.live_model_catalog.iter().find(|m| m.id == raw_model_id) {
                    for pid in &cat.providers {
                        if let Some(ready) = self
                            .live_providers
                            .iter()
                            .find(|p| p.id == *pid && is_ready_provider(p))
                        {
                            return route_for_provider(ready, raw_model_id.to_owned());
                        }
                    }
                }

                // 2. Exact model match in ready Gateway provider's discovered_models
                if let Some(ready) = self.live_providers.iter().find(|p| {
                    is_ready_provider(p)
                        && p.discovered_models
                            .as_ref()
                            .is_some_and(|ms| ms.iter().any(|m| m == raw_model_id))
                }) {
                    return route_for_provider(ready, raw_model_id.to_owned());
                }

                // 3. Exact model match in active Gateway OAuth subscription
                if let Some(sub) = self.live_subscriptions.iter().find(|s| {
                    is_ready_subscription(s)
                        && (s.available_models.iter().any(|m| m == raw_model_id)
                            || s.discovered_models
                                .iter()
                                .any(|m| m.available && m.id == raw_model_id))
                }) {
                    return route_for_subscription(sub, raw_model_id.to_owned());
                }

                let m_low = raw_model_id.trim().to_ascii_lowercase();
                let looks_claude = m_low.contains("claude")
                    || m_low.contains("sonnet")
                    || m_low.contains("opus")
                    || m_low.contains("haiku");
                let looks_codex = m_low.contains("gpt")
                    || m_low.contains("codex")
                    || m_low.starts_with("o1")
                    || m_low.starts_with("o3")
                    || m_low.starts_with("o4");
                let is_untouched_default = raw_model_id == self.config.default_model_id
                    && raw_model_id == "claude-sonnet-4-5";

                // 4. Family match against ready subscriptions & providers
                if looks_claude {
                    if let Some(sub) = self
                        .live_subscriptions
                        .iter()
                        .find(|s| is_ready_subscription(s) && s.adapter_id == "claude_oauth")
                    {
                        return route_for_subscription(sub, raw_model_id.to_owned());
                    }
                    if let Some(ready) = self.live_providers.iter().find(|p| {
                        is_ready_provider(p)
                            && (p.protocol.eq_ignore_ascii_case("anthropic")
                                || p.id.to_ascii_lowercase().contains("anthropic")
                                || p.id.to_ascii_lowercase().contains("claude"))
                    }) {
                        return route_for_provider(ready, raw_model_id.to_owned());
                    }
                }
                if looks_codex {
                    if let Some(sub) = self.live_subscriptions.iter().find(|s| {
                        is_ready_subscription(s)
                            && matches!(
                                s.adapter_id.as_str(),
                                "openai_chatgpt" | "openai_siwc" | "copilot"
                            )
                    }) {
                        return route_for_subscription(sub, raw_model_id.to_owned());
                    }
                    if let Some(ready) = self.live_providers.iter().find(|p| {
                        is_ready_provider(p)
                            && (p.id.to_ascii_lowercase().contains("openai")
                                || p.display_name().to_ascii_lowercase().contains("openai"))
                    }) {
                        return route_for_provider(ready, raw_model_id.to_owned());
                    }
                }

                // 5. Fallback to any ready Gateway provider or subscription
                if is_untouched_default {
                    if let Some(ready) = self.live_providers.iter().find(|p| is_ready_provider(p)) {
                        let model = ready
                            .discovered_models
                            .as_ref()
                            .and_then(|ms| ms.first().cloned())
                            .unwrap_or_else(|| raw_model_id.to_owned());
                        return route_for_provider(ready, model);
                    }
                    if let Some(sub) = self
                        .live_subscriptions
                        .iter()
                        .find(|s| is_ready_subscription(s))
                    {
                        let model = sub
                            .available_models
                            .first()
                            .cloned()
                            .or_else(|| {
                                sub.discovered_models
                                    .iter()
                                    .find(|m| m.available)
                                    .map(|m| m.id.clone())
                            })
                            .unwrap_or_else(|| raw_model_id.to_owned());
                        return route_for_subscription(sub, model);
                    }
                }

                if let Some(ready) = self.live_providers.iter().find(|p| is_ready_provider(p)) {
                    return route_for_provider(ready, raw_model_id.to_owned());
                }
                if let Some(sub) = self
                    .live_subscriptions
                    .iter()
                    .find(|s| is_ready_subscription(s))
                {
                    return route_for_subscription(sub, raw_model_id.to_owned());
                }
            }
        }

        let (provider, model_id) = self.resolve_native_provider_and_model(raw_model_id);
        NativeHarnessRoute {
            provider,
            model_id,
            extra_env: Vec::new(),
        }
    }

    /// Resolves `(--provider, --model)` for a Native (`QioQio`) `qioqio-harness` turn.
    /// Prevents stale non-API CLI providers in `~/.qioqio/config.toml` (such as `codex-cli`)
    /// from blocking turns when the user picked a model or already has a ready Gateway provider.
    #[must_use]
    pub fn resolve_native_provider_and_model(
        &self,
        raw_model_id: &str,
    ) -> (Option<String>, Option<String>) {
        fn infer_canonical_provider(model_id: &str) -> Option<&'static str> {
            let s = model_id.trim().to_ascii_lowercase();
            if s.contains("claude")
                || s.contains("sonnet")
                || s.contains("opus")
                || s.contains("haiku")
            {
                Some("anthropic")
            } else if s.contains("gpt")
                || s.contains("codex")
                || s.starts_with("o1")
                || s.starts_with("o3")
                || s.starts_with("o4")
            {
                Some("openai")
            } else if s.contains("deepseek") {
                Some("deepseek")
            } else if s.contains("gemini") {
                Some("gemini")
            } else if s.contains("glm") || s.contains("zhipu") {
                Some("zhipu")
            } else if s.contains("minimax") {
                Some("minimax")
            } else if s.contains("kimi") || s.contains("moonshot") {
                Some("moonshot")
            } else if s.contains("openrouter") {
                Some("openrouter")
            } else {
                None
            }
        }

        let is_ready_provider = |p: &&GatewayProviderSummary| {
            p.enabled && !p.health.eq_ignore_ascii_case("down") && (p.key_stored || p.is_local())
        };

        // 1. Exact Gateway catalog model -> ready provider match
        if let Some(cat) = self.live_model_catalog.iter().find(|m| m.id == raw_model_id) {
            for pid in &cat.providers {
                if let Some(ready) = self
                    .live_providers
                    .iter()
                    .find(|p| p.id == *pid && is_ready_provider(p))
                {
                    return (Some(ready.id.clone()), Some(raw_model_id.to_owned()));
                }
            }
        }

        // 1b. Exact match in ready provider's discovered_models
        if let Some(ready) = self.live_providers.iter().find(|p| {
            is_ready_provider(p)
                && p.discovered_models
                    .as_ref()
                    .is_some_and(|ms| ms.iter().any(|m| m == raw_model_id))
        }) {
            return (Some(ready.id.clone()), Some(raw_model_id.to_owned()));
        }

        let inferred = infer_canonical_provider(raw_model_id);
        let is_untouched_default = raw_model_id == self.config.default_model_id
            && raw_model_id == "claude-sonnet-4-5";

        // 2. Match inferred canonical provider against ready Gateway providers
        if let Some(canon) = inferred
            && let Some(ready) = self.live_providers.iter().find(|p| {
                is_ready_provider(p)
                    && (p.id.eq_ignore_ascii_case(canon)
                        || p.id.to_ascii_lowercase().contains(canon)
                        || p.display_name().to_ascii_lowercase().contains(canon))
            })
        {
            return (Some(ready.id.clone()), Some(raw_model_id.to_owned()));
        }

        // 3. Explicit user-selected model: forward both inferred provider and model id
        if !is_untouched_default {
            return (inferred.map(str::to_owned), Some(raw_model_id.to_owned()));
        }

        // 4. Untouched default model: if user has ANY ready Gateway provider, use it rather than
        //    letting a stale CLI provider in `~/.qioqio/config.toml` fail closed.
        if let Some(ready) = self.live_providers.iter().find(|p| is_ready_provider(p)) {
            return (Some(ready.id.clone()), None);
        }

        (None, None)
    }

    /// Returns the last user prompt in the active thread (used by the ErrorBanner Retry action).
    #[must_use]
    pub fn last_user_prompt(&self) -> Option<String> {
        self.active_timeline().iter().rev().find_map(|item| match item {
            TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        })
    }

    pub fn cancel_agent_backend_switch(&mut self) {
        self.pending_agent_switch = None;
    }

    /// Compresses a thread's conversation history and active file changes into a structured
    /// handoff prompt suitable for starting a fresh session with a different agent backend.
    #[must_use]
    pub fn build_session_handoff_prompt(
        &self,
        source_thread_id: &str,
        from: AgentBackend,
        to: AgentBackend,
    ) -> String {
        fn compact_text(raw: &str, max_chars: usize) -> String {
            let single_line: String = raw
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if single_line.chars().count() <= max_chars {
                single_line
            } else {
                let mut s: String = single_line
                    .chars()
                    .take(max_chars.saturating_sub(1))
                    .collect();
                s.push('…');
                s
            }
        }

        let title = self
            .threads
            .iter()
            .find(|t| t.id == source_thread_id)
            .map(|t| t.title.as_str())
            .unwrap_or("Previous session");
        let project_name = self
            .threads
            .iter()
            .find(|t| t.id == source_thread_id)
            .and_then(|t| self.projects.iter().find(|p| p.id == t.project_id))
            .map(|p| p.name.as_str())
            .unwrap_or("workspace");

        let items = self
            .timelines
            .get(source_thread_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut entries: Vec<String> = Vec::new();
        for item in items {
            match item {
                TimelineItem::UserMessage { text, .. } => {
                    let trimmed = compact_text(text, 260);
                    if !trimmed.is_empty() {
                        entries.push(format!("- **User**: {trimmed}"));
                    }
                }
                TimelineItem::SessionHandoff {
                    from_backend,
                    to_backend,
                    source_title,
                    ..
                } => {
                    entries.push(format!(
                        "- **Session Handoff**: {} → {} ({})",
                        from_backend.display_name(),
                        to_backend.display_name(),
                        compact_text(source_title, 80)
                    ));
                }
                TimelineItem::AssistantTurn {
                    markdown, work_log, ..
                } => {
                    let trimmed = compact_text(markdown, 360);
                    let tool_note = if work_log.is_empty() {
                        String::new()
                    } else {
                        let names: Vec<&str> = work_log
                            .iter()
                            .take(4)
                            .map(|w| w.summary.as_str())
                            .collect();
                        format!(" _(tools: {})_", names.join(", "))
                    };
                    if !trimmed.is_empty() || !tool_note.is_empty() {
                        entries.push(format!("- **Assistant**: {trimmed}{tool_note}"));
                    }
                }
                _ => {}
            }
        }

        let condensed_lines = if entries.len() > 10 {
            let omitted = entries.len() - 10;
            let mut out = Vec::with_capacity(11);
            out.extend_from_slice(&entries[..2]);
            out.push(format!("- _(... {omitted} earlier messages compressed ...)_"));
            out.extend_from_slice(&entries[entries.len() - 8..]);
            out
        } else {
            entries
        };

        let diffs = self
            .diffs
            .get(source_thread_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut out = format!(
            "[Session Handoff · Compressed Context: {} → {}]\n\
             Previous Thread: {}\n\
             Workspace: {}\n\n\
             ### Condensed Conversation Summary\n",
            from.display_name(),
            to.display_name(),
            title,
            project_name,
        );
        if condensed_lines.is_empty() {
            out.push_str("- (No text messages captured)\n");
        } else {
            for line in condensed_lines {
                out.push_str(&line);
                out.push('\n');
            }
        }

        if !diffs.is_empty() {
            out.push_str("\n### Modified Files in Previous Session\n");
            for f in diffs.iter().take(10) {
                out.push_str(&format!("- `{}` (+{} -{})\n", f.path, f.added, f.removed));
            }
        }

        out.push_str(&format!(
            "\n---\nContinue seamlessly as {} from this compressed session handoff. Briefly acknowledge the context and proceed with the latest goal.",
            to.display_name()
        ));
        out
    }

    /// Opens the "Confirm Undo" secondary confirmation dialog targeting user message `msg_id`,
    /// inspecting the nearest pre-turn checkpoint and any changed files since that point.
    pub fn request_undo_to_user_message(&mut self, msg_id: &str) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        let Some(items) = self.timelines.get(&tid) else {
            return;
        };
        let Some(idx) = items.iter().position(|item| {
            matches!(item, TimelineItem::UserMessage { id, .. } if id == msg_id)
        }) else {
            return;
        };
        let (prompt_preview, attachment_count) = match &items[idx] {
            TimelineItem::UserMessage { text, chips, .. } => {
                (text.chars().take(120).collect::<String>(), chips.len())
            }
            _ => return,
        };
        let (checkpoint_turn, checkpoint_git_ref) = items[..idx]
            .iter()
            .rev()
            .find_map(|item| match item {
                TimelineItem::CheckpointMarker {
                    turn_index,
                    git_ref,
                    ..
                } => Some((Some(*turn_index), Some(git_ref.clone()))),
                _ => None,
            })
            .unwrap_or((None, None));

        let changed_files = if let Some(ref gref) = checkpoint_git_ref {
            let live = self
                .active_workdir()
                .map(|wd| git_changed_files_since_ref(&wd, gref))
                .unwrap_or_default();
            if !live.is_empty() {
                live.into_iter()
                    .map(|(path, added, removed)| UndoChangedFile {
                        path,
                        added,
                        removed,
                    })
                    .collect()
            } else {
                self.diffs
                    .get(&tid)
                    .map(|files| {
                        files
                            .iter()
                            .map(|f| UndoChangedFile {
                                path: f.path.clone(),
                                added: f.added,
                                removed: f.removed,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            }
        } else {
            Vec::new()
        };

        self.pending_undo_confirm = Some(PendingUndoConfirm {
            thread_id: tid,
            msg_id: msg_id.to_owned(),
            prompt_preview,
            attachment_count,
            checkpoint_turn,
            checkpoint_git_ref,
            changed_files,
            revert_files: false,
        });
    }

    pub fn cancel_pending_undo(&mut self) {
        self.pending_undo_confirm = None;
    }

    /// Reverts the active thread to just before the user message `msg_id`, returning its original
    /// prompt text and attachments (`composer_chips`) so the composer can repopulate both.
    pub fn revert_thread_to_user_message(&mut self, msg_id: &str) -> Option<RevertedPrompt> {
        let tid = self.active_thread_id.clone()?;
        let (original_text, original_chips, idx) = {
            let items = self.timelines.get(&tid)?;
            let idx = items.iter().position(|item| {
                matches!(item, TimelineItem::UserMessage { id, .. } if id == msg_id)
            })?;
            match &items[idx] {
                TimelineItem::UserMessage { text, chips, .. } => {
                    (text.clone(), chips.clone(), idx)
                }
                _ => return None,
            }
        };

        if self.active_thread().is_some_and(|t| t.status.is_active_work()) {
            self.sim_generation += 1;
            if let Some(handle) = self.active_live_turn.take() {
                handle.cancel();
            }
            if let Some(bridge) = &self.active_harness_bridge {
                let _ = bridge.cancel_current_turn(None);
            }
        }

        if let Some(items) = self.timelines.get_mut(&tid) {
            items.truncate(idx);
        }
        self.composer_chips = original_chips.clone();
        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.status = SessionStatus::Idle;
            t.updated_at = Utc::now().format("%H:%M").to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.db.upsert_thread(t);
        }
        let detail = if original_chips.is_empty() {
            "Prompt restored to input box for editing".to_owned()
        } else {
            format!(
                "Prompt and {} attachment(s) restored to input box",
                original_chips.len()
            )
        };
        self.push_toast(ToastLevel::Info, "Reverted to message", Some(detail));
        Some(RevertedPrompt {
            text: original_text,
            chips: original_chips,
        })
    }

    pub fn dismiss_error_banner(&mut self, banner_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::ErrorBanner { id, dismissed, .. } = item
                    && id == banner_id
                {
                    *dismissed = true;
                }
            }
        }
        self.set_active_status(SessionStatus::Idle);
    }

    pub fn restore_checkpoint(&mut self, turn_index: usize, git_ref: &str) {
        self.diff_scope = DiffScope::Checkpoint(turn_index);
        self.push_toast(
            ToastLevel::Info,
            format!("Restored checkpoint #{turn_index}"),
            Some(format!("Mock worktree reset to {git_ref}")),
        );
    }

    pub fn toggle_diff_file_staged(&mut self, file_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(files) = self.diffs.get_mut(&tid)
        {
            for file in files {
                if file.id == file_id {
                    file.staged = !file.staged;
                    for hunk in &mut file.hunks {
                        hunk.staged = file.staged;
                    }
                }
            }
        }
    }

    pub fn toggle_hunk_staged(&mut self, file_id: &str, hunk_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(files) = self.diffs.get_mut(&tid)
        {
            for file in files {
                if file.id == file_id {
                    for hunk in &mut file.hunks {
                        if hunk.id == hunk_id {
                            hunk.staged = !hunk.staged;
                        }
                    }
                    file.staged = file.hunks.iter().all(|h| h.staged);
                }
            }
        }
    }

    pub fn add_composer_chip(&mut self, kind: ContextChipKind, label: &str, detail: &str) {
        if self.composer_chips.iter().any(|c| c.label == label) {
            return;
        }
        self.composer_chips.push(ContextChip {
            id: Uuid::new_v4().to_string(),
            kind,
            label: label.to_string(),
            detail: detail.to_string(),
        });
    }

    pub fn remove_composer_chip(&mut self, chip_id: &str) {
        self.composer_chips.retain(|c| c.id != chip_id);
    }

    pub fn stop_thread(&mut self, thread_id: &str) {
        self.sim_generation += 1;
        if let Some(handle) = self.active_live_turn.take() {
            handle.cancel();
        }
        if let Some(bridge) = &self.active_harness_bridge {
            let _ = bridge.cancel_current_turn(None);
        }
        if let Some(items) = self.timelines.get_mut(thread_id) {
            for item in items {
                if let TimelineItem::AssistantTurn {
                    is_streaming,
                    thinking,
                    ..
                } = item
                {
                    *is_streaming = false;
                    if let Some(tb) = thinking {
                        tb.is_active = false;
                    }
                }
            }
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = SessionStatus::Idle;
            let _ = self.db.upsert_thread(t);
        }
        self.refresh_db_stats();
        self.push_toast(ToastLevel::Info, "Generation paused", None);
    }

    pub fn stop_active_stream(&mut self) {
        if let Some(tid) = self.active_thread_id.clone() {
            self.stop_thread(&tid);
        } else {
            self.sim_generation += 1;
        }
    }

    fn ensure_prompt_history_seeded(&mut self) {
        if !self.prompt_history.is_empty() {
            return;
        }
        let Some(tid) = self.active_thread_id.as_ref() else {
            return;
        };
        let Some(items) = self.timelines.get(tid) else {
            return;
        };
        for item in items {
            if let TimelineItem::UserMessage { text, .. } = item {
                let trimmed = text.trim();
                if !trimmed.is_empty()
                    && self.prompt_history.last().map(String::as_str) != Some(trimmed)
                {
                    self.prompt_history.push(trimmed.to_owned());
                    if self.prompt_history.len() > 50 {
                        self.prompt_history.remove(0);
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn has_prompt_history(&self) -> bool {
        if !self.prompt_history.is_empty() {
            return true;
        }
        self.active_timeline()
            .iter()
            .any(|item| matches!(item, TimelineItem::UserMessage { text, .. } if !text.trim().is_empty()))
    }

    pub fn reset_prompt_history_navigation(&mut self) {
        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;
    }

    pub fn prompt_history_prev_with_draft(&mut self, current_input: &str) -> Option<String> {
        self.ensure_prompt_history_seeded();
        if self.prompt_history.is_empty() {
            return None;
        }
        let next_idx = match self.prompt_history_cursor {
            None => {
                self.prompt_history_draft = Some(current_input.to_owned());
                self.prompt_history.len() - 1
            }
            Some(0) => return None,
            Some(i) => i - 1,
        };
        self.prompt_history_cursor = Some(next_idx);
        self.prompt_history.get(next_idx).cloned()
    }

    pub fn prompt_history_prev(&mut self) -> Option<String> {
        self.ensure_prompt_history_seeded();
        if self.prompt_history.is_empty() {
            return None;
        }
        let next_idx = match self.prompt_history_cursor {
            None => self.prompt_history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.prompt_history_cursor = Some(next_idx);
        self.prompt_history.get(next_idx).cloned()
    }

    pub fn prompt_history_next(&mut self) -> Option<String> {
        let cur = self.prompt_history_cursor?;
        if cur + 1 >= self.prompt_history.len() {
            self.prompt_history_cursor = None;
            return Some(self.prompt_history_draft.take().unwrap_or_default());
        }
        let next_idx = cur + 1;
        self.prompt_history_cursor = Some(next_idx);
        self.prompt_history.get(next_idx).cloned()
    }

    /// Submits composer text; returns `Some((thread_id, turn_id, prompt))` when a
    /// live stream should be started.
    pub fn submit_composer_text(&mut self, raw_text: &str) -> Option<(String, String, String)> {
        let text = raw_text.trim();
        if text.is_empty() {
            return None;
        }
        self.prompt_history_cursor = None;
        self.prompt_history_draft = None;

        // Handle slash commands directly
        if let Some(cmd) = text.split_whitespace().next()
            && cmd.starts_with('/')
        {
            match cmd {
                "/plan" => {
                    self.set_active_work_mode(WorkMode::Plan);
                    self.push_toast(ToastLevel::Info, "Switched to Plan mode", None);
                    return None;
                }
                "/act" => {
                    self.set_active_work_mode(WorkMode::Act);
                    self.push_toast(ToastLevel::Info, "Switched to Act mode", None);
                    return None;
                }
                "/auto" => {
                    self.set_active_work_mode(WorkMode::Auto);
                    self.push_toast(ToastLevel::Info, "Switched to Auto mode", None);
                    return None;
                }
                "/diff" => {
                    self.toggle_right_dock(RightDockTab::Diff);
                    return None;
                }
                "/tree" => {
                    self.toggle_right_dock(RightDockTab::SessionTree);
                    return None;
                }
                "/terminal" | "/term" => {
                    self.terminal_open = !self.terminal_open;
                    return None;
                }
                "/checkpoint" => {
                    self.inject_checkpoint_and_diff();
                    return None;
                }
                "/compact" => {
                    self.set_context_usage_percent(18);
                    self.push_toast(ToastLevel::Success, "Context compacted to 18%", None);
                    return None;
                }
                "/clear" => {
                    if let Some(tid) = self.active_thread_id.clone() {
                        self.timelines.insert(tid, Vec::new());
                    }
                    self.push_toast(ToastLevel::Info, "Cleared active thread timeline", None);
                    return None;
                }
                _ => {}
            }
        }

        if self.prompt_history.last().map(String::as_str) != Some(text) {
            self.prompt_history.push(text.to_string());
            if self.prompt_history.len() > 50 {
                self.prompt_history.remove(0);
            }
        }

        let thread_id = match self.active_thread_id.clone() {
            Some(id) => id,
            None => self.create_thread(None, Some(text.chars().take(48).collect())),
        };

        // If already streaming, queue the follow-up message (T3 Code UX!)
        if self.active_thread().is_some_and(|t| t.status.is_active_work()) {
            self.queued_messages
                .entry(thread_id)
                .or_default()
                .push(QueuedMessage {
                    id: Uuid::new_v4().to_string(),
                    text: text.to_string(),
                    created_at: Utc::now().format("%H:%M").to_string(),
                });
            self.push_toast(ToastLevel::Info, "Queued follow-up message", None);
            return None;
        }

        let chips = std::mem::take(&mut self.composer_chips);
        let context_header = if chips.is_empty() {
            String::new()
        } else {
            let refs: Vec<String> = chips
                .iter()
                .map(|c| match c.kind {
                    ContextChipKind::Skill => {
                        let name = c.label.trim_start_matches('$');
                        if c.detail.is_empty() {
                            format!("Skill ${name}")
                        } else {
                            format!("Skill ${name} (read instructions from {})", c.detail)
                        }
                    }
                    _ => {
                        let clean = c.label.trim_start_matches('@');
                        if c.detail.is_empty()
                            || c.detail == clean
                            || c.detail == "Workspace file"
                        {
                            clean.to_string()
                        } else {
                            format!("{clean} ({})", c.detail)
                        }
                    }
                })
                .collect();
            format!("[Attached context: {}]\n\n", refs.join(", "))
        };
        let prompt_for_agent = format!("{context_header}{text}");
        let model_id = self.effective_turn_model_id(&thread_id, self.active_agent_backend);
        let backend = self.active_agent_backend;
        self.set_thread_agent_backend(&thread_id, backend);
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.clone()).or_default();
        timeline.push(TimelineItem::UserMessage {
            id: format!("u-{}", &Uuid::new_v4().to_string()[..8]),
            text: text.to_string(),
            chips,
            timestamp: Utc::now().format("%H:%M").to_string(),
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
            model_id,
            agent_backend: Some(backend),
            thinking: Some(ThinkingBlock {
                text: String::new(),
                duration_ms: 0,
                expanded: true,
                is_active: true,
            }),
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
        let _ = self.db.replace_thread_timeline(&thread_id, timeline);

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            if Self::is_default_draft_title(&t.title) {
                t.title = text.chars().take(54).collect();
            }
            t.status = SessionStatus::Streaming;
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.db.upsert_thread(t);
        }

        self.pending_scroll_to_bottom = true;
        self.timeline_scrolled_up = false;
        self.sim_generation += 1;
        Some((thread_id, turn_id, prompt_for_agent))
    }

    /// Starts an agent-switch handoff turn as a structured `TimelineItem::SessionHandoff`
    /// system event (not a user chat message and not added to composer prompt history).
    pub fn submit_session_handoff(
        &mut self,
        req: &PendingAgentSwitch,
        handoff_prompt: &str,
    ) -> Option<(String, String, String)> {
        let thread_id = self.active_thread_id.clone()?;
        self.set_thread_agent_backend(&thread_id, req.to_backend);
        let model_id = self.effective_turn_model_id(&thread_id, req.to_backend);
        let turn_id = format!("turn-{}", &Uuid::new_v4().to_string()[..8]);
        let timeline = self.timelines.entry(thread_id.clone()).or_default();
        timeline.push(TimelineItem::SessionHandoff {
            id: format!("handoff-{}", &Uuid::new_v4().to_string()[..8]),
            from_backend: req.from_backend,
            to_backend: req.to_backend,
            source_thread_id: req.source_thread_id.clone(),
            source_title: req.source_title.clone(),
            message_count: req.message_count,
            turn_count: req.turn_count,
            payload: handoff_prompt.to_owned(),
            status: HandoffStatus::Pending,
            timestamp: Utc::now().format("%H:%M").to_string(),
            expanded: false,
        });
        timeline.push(TimelineItem::AssistantTurn {
            id: turn_id.clone(),
            model_id,
            agent_backend: Some(req.to_backend),
            thinking: Some(ThinkingBlock {
                text: String::new(),
                duration_ms: 0,
                expanded: false,
                is_active: true,
            }),
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: String::new(),
            is_streaming: true,
            duration_ms: 0,
            tokens_in: 0,
            tokens_out: 0,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
        let _ = self.db.replace_thread_timeline(&thread_id, timeline);

        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.status = SessionStatus::Streaming;
            t.updated_at = "now".to_string();
            t.last_activity_ms = Utc::now().timestamp_millis();
            let _ = self.db.upsert_thread(t);
        }

        self.pending_scroll_to_bottom = true;
        self.timeline_scrolled_up = false;
        self.sim_generation += 1;
        Some((thread_id, turn_id, handoff_prompt.to_owned()))
    }

    pub fn apply_stream_delta(&mut self, delta: MockStreamDelta) {
        match delta {
            MockStreamDelta::ThinkingChunk {
                generation,
                thread_id,
                turn_id,
                chunk,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking: Some(tb),
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            tb.text.push_str(&chunk);
                            tb.duration_ms += 450;
                            *duration_ms += 450;
                            break;
                        }
                    }
                }
            }
            MockStreamDelta::ToolUpdate {
                generation,
                thread_id,
                turn_id,
                entry,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = if entry.status == ToolStatus::Running {
                        SessionStatus::RunningTools
                    } else {
                        SessionStatus::Streaming
                    };
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                            && *id == turn_id
                        {
                            if let Some(existing) = work_log.iter_mut().find(|e| e.id == entry.id) {
                                *existing = entry;
                            } else {
                                work_log.push(entry);
                            }
                            break;
                        }
                    }
                }
            }
            MockStreamDelta::MarkdownChunk {
                generation,
                thread_id,
                turn_id,
                chunk,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            markdown,
                            tokens_out,
                            duration_ms,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                            }
                            markdown.push_str(&chunk);
                            *tokens_out += (chunk.len() / 3).max(4) as u64;
                            *duration_ms += 120;
                            break;
                        }
                    }
                }
            }
            MockStreamDelta::TerminalBytes { generation, bytes } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(term) = self.terminals.get_mut(self.active_terminal_idx) {
                    term.feed_bytes(&bytes);
                }
            }
            MockStreamDelta::TurnComplete {
                generation,
                thread_id,
                turn_id,
            } => {
                if generation != self.sim_generation {
                    return;
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                            }
                            break;
                        }
                    }
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Delivered;
                        }
                    }
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    t.context_used_tokens = (t.context_used_tokens + 2_400).min(t.context_limit_tokens);
                    let _ = self.db.upsert_thread(t);
                }
                self.refresh_db_stats();
            }
        }
    }

    /// Applies a live [`HarnessUiDelta`] received from a real `qioqio-daemon` / `qioqiod` session.
    pub fn apply_harness_delta(&mut self, delta: HarnessUiDelta) {
        match delta {
            HarnessUiDelta::Connected { session_id, head_seq } => {
                self.push_toast(
                    ToastLevel::Success,
                    format!("Attached to session {session_id}"),
                    Some(format!("head_seq={head_seq}")),
                );
            }
            HarnessUiDelta::MarkdownChunk {
                thread_id,
                turn_id,
                chunk,
                tokens_out,
            } => {
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            markdown,
                            tokens_out: turn_tokens,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                            }
                            markdown.push_str(&chunk);
                            *turn_tokens += tokens_out.max((chunk.len() / 4) as u64);
                            break;
                        }
                    }
                }
            }
            HarnessUiDelta::ToolUpdate {
                thread_id,
                turn_id,
                entry,
            } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = if entry.status == ToolStatus::Running {
                        SessionStatus::RunningTools
                    } else {
                        SessionStatus::Streaming
                    };
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                            && *id == turn_id
                        {
                            if let Some(existing) = work_log.iter_mut().find(|e| e.id == entry.id) {
                                *existing = entry;
                            } else {
                                work_log.push(entry);
                            }
                            break;
                        }
                    }
                }
            }
            HarnessUiDelta::ApprovalRequested {
                thread_id,
                request_id,
                tier,
                tool_name,
                prompt,
                reason,
            } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::PendingApproval;
                }
                let items = self.timelines.entry(thread_id).or_default();
                items.push(TimelineItem::ApprovalCard {
                    id: request_id,
                    tier,
                    tool_name,
                    target: prompt.clone(),
                    preview: prompt,
                    reason,
                    resolution: None,
                });
            }
            HarnessUiDelta::Notice { kind, message } => {
                let level = if kind.starts_with("error") {
                    ToastLevel::Error
                } else {
                    ToastLevel::Warning
                };
                self.push_toast(level, kind, Some(message));
            }
            HarnessUiDelta::AcpCapabilities {
                executor_id,
                options,
            } => {
                self.record_acp_capabilities(&executor_id, options);
            }
            HarnessUiDelta::TurnComplete { thread_id, turn_id } => {
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                            }
                            break;
                        }
                    }
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Delivered;
                        }
                    }
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    let _ = self.db.upsert_thread(t);
                }
            }
            HarnessUiDelta::Disconnected { reason } => {
                self.push_toast(ToastLevel::Warning, "Harness Disconnected", Some(reason));
            }
        }
    }

    /// Applies a live streaming event from a real local `qioqio-harness` subprocess turn.
    pub fn apply_live_turn_event(&mut self, ev: LiveTurnEvent) {
        match ev {
            LiveTurnEvent::ThinkingDelta {
                thread_id,
                turn_id,
                delta,
            } => {
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking: Some(tb),
                            ..
                        } = item
                            && *id == turn_id
                        {
                            tb.text.push_str(&delta);
                            tb.is_active = true;
                            break;
                        }
                    }
                }
            }
            LiveTurnEvent::MarkdownChunk {
                thread_id,
                turn_id,
                chunk,
            } => {
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            thinking,
                            markdown,
                            tokens_out,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                            }
                            markdown.push_str(&chunk);
                            *tokens_out += (chunk.len() / 4).max(1) as u64;
                            break;
                        }
                    }
                }
            }
            LiveTurnEvent::ToolUpdate {
                thread_id,
                turn_id,
                entry,
            } => {
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = if entry.status == ToolStatus::Running {
                        SessionStatus::RunningTools
                    } else {
                        SessionStatus::Streaming
                    };
                }
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                            && *id == turn_id
                        {
                            if let Some(existing) = work_log.iter_mut().find(|e| e.id == entry.id) {
                                *existing = entry;
                            } else {
                                work_log.push(entry);
                            }
                            break;
                        }
                    }
                }
            }
            LiveTurnEvent::AcpCapabilities {
                executor_id,
                options,
                ..
            } => {
                self.record_acp_capabilities(&executor_id, options);
            }
            LiveTurnEvent::TurnComplete {
                thread_id,
                turn_id,
                final_text,
                tokens_in,
                tokens_out,
            } => {
                self.active_live_turn = None;
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            work_log,
                            markdown,
                            tokens_in: t_in,
                            tokens_out: t_out,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                                if tb.text.trim().is_empty() {
                                    tb.expanded = false;
                                }
                            }
                            for entry in work_log.iter_mut() {
                                if entry.status == ToolStatus::Running {
                                    entry.status = ToolStatus::Success;
                                }
                            }
                            if markdown.trim().is_empty()
                                && let Some(txt) = final_text
                            {
                                *markdown = txt;
                            }
                            if tokens_in > 0 {
                                *t_in = tokens_in;
                            }
                            if tokens_out > 0 {
                                *t_out = tokens_out;
                            }
                            break;
                        }
                    }
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Delivered;
                        }
                    }
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Completed;
                    t.last_activity_ms = Utc::now().timestamp_millis();
                    let _ = self.db.upsert_thread(t);
                }
                self.refresh_db_stats();
            }
            LiveTurnEvent::TurnError {
                thread_id,
                turn_id,
                message,
            } => {
                self.active_live_turn = None;
                if let Some(items) = self.timelines.get_mut(&thread_id) {
                    for item in items.iter_mut().rev() {
                        if let TimelineItem::AssistantTurn {
                            id,
                            is_streaming,
                            thinking,
                            ..
                        } = item
                            && *id == turn_id
                        {
                            *is_streaming = false;
                            if let Some(tb) = thinking {
                                tb.is_active = false;
                                tb.expanded = false;
                            }
                            break;
                        }
                    }
                    let lower_msg = message.to_ascii_lowercase();
                    let is_auth_err = lower_msg.contains("401")
                        || lower_msg.contains("api key")
                        || lower_msg.contains("auth");
                    let cli_provider_hint = lower_msg.contains("'codex-cli'")
                        || lower_msg.contains("'claude-code'")
                        || lower_msg.contains("'antigravity'");
                    let enriched_detail = if is_auth_err && cli_provider_hint {
                        format!(
                            "{message}\n\nTip: To run local Codex / Claude Code / Antigravity without an API key, switch the Agent selector (bottom-right) to that ACP agent — or configure an API key under Resources → Providers."
                        )
                    } else {
                        message.clone()
                    };
                    items.push(TimelineItem::ErrorBanner {
                        id: format!("live-err-{}", &Uuid::new_v4().to_string()[..6]),
                        error_kind: if is_auth_err {
                            ErrorKind::AuthExpired
                        } else {
                            ErrorKind::SandboxTimeout
                        },
                        title: if is_auth_err {
                            "Provider API Key Required".into()
                        } else {
                            "Live Harness Execution Failed".into()
                        },
                        detail: enriched_detail,
                        recoverable: true,
                        dismissed: false,
                    });
                    for item in items.iter_mut() {
                        if let TimelineItem::SessionHandoff { status, .. } = item
                            && *status == HandoffStatus::Pending
                        {
                            *status = HandoffStatus::Failed;
                        }
                    }
                    let _ = self.db.replace_thread_timeline(&thread_id, items);
                }
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                    t.status = SessionStatus::Error;
                    let _ = self.db.upsert_thread(t);
                }
                self.push_toast(ToastLevel::Error, "Live Harness Turn Failed", Some(message));
                self.refresh_db_stats();
            }
        }
    }

    pub fn remove_queued_message(&mut self, msg_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(list) = self.queued_messages.get_mut(&tid)
        {
            list.retain(|m| m.id != msg_id);
        }
    }

    // --- Developer Panel Event Injectors ---

    fn ensure_active_thread(&mut self) -> ThreadId {
        match self.active_thread_id.clone() {
            Some(id) => id,
            None => self.create_thread(None, Some("Dev Panel Sandbox Thread".into())),
        }
    }

    pub fn inject_thinking_and_markdown(&mut self) {
        let tid = self.ensure_active_thread();
        let model_id = self
            .active_thread()
            .map(|t| t.model_id.clone())
            .unwrap_or_else(|| "claude-sonnet-4-5".into());
        let active_backend = self.active_agent_backend;
        self.timelines.entry(tid).or_default().push(
            TimelineItem::AssistantTurn {
                id: format!("inj-md-{}", &Uuid::new_v4().to_string()[..6]),
                model_id,
                agent_backend: Some(active_backend),
                thinking: Some(ThinkingBlock {
                    text: "Injected via Developer Panel: verifying pulldown-cmark GFM tables and Tree-sitter syntax tokens.".into(),
                    duration_ms: 1_240,
                    expanded: true,
                    is_active: false,
                }),
                work_log: Vec::new(),
                work_log_collapsed: false,
                markdown: "### Injected Rich Markdown Turn\n\nRendered via **`pulldown-cmark`** + **`tree-sitter`**:\n\n```typescript\nexport async function syncThread(id: string): Promise<number> {\n  const res = await fetch(`/v1/threads/${id}`);\n  return res.status;\n}\n```\n\n- [x] Verified syntax tokens\n- [x] Verified dark/light palette".into(),
                is_streaming: false,
                duration_ms: 1_920,
                tokens_in: 3_100,
                tokens_out: 480,
                cached_tokens: 2_100,
                cost_usd: 0.011,
            },
        );
        self.set_active_status(SessionStatus::Completed);
    }

    pub fn inject_tool_call(&mut self, kind: ToolKind, status: ToolStatus) {
        let tid = self.ensure_active_thread();
        let entry = WorkLogEntry {
            id: format!("inj-tool-{}", &Uuid::new_v4().to_string()[..6]),
            kind,
            title: format!("Injected {} step", kind.label()),
            target: match kind {
                ToolKind::Read => "crates/desktop/src/ui/shell.rs:1-80".into(),
                ToolKind::Search => "rg \"DesktopStore\" crates/desktop".into(),
                ToolKind::Edit => "crates/desktop/src/ui/dev_panel.rs".into(),
                ToolKind::Write => "crates/desktop/src/new_widget.rs".into(),
                ToolKind::Bash => "cargo test -p qioqio-desktop".into(),
                ToolKind::SubAgent => "spawn_subagent(role=\"UI Verifier\")".into(),
                ToolKind::Mcp => "mcp://blackboard/write { key: \"status\" }".into(),
            },
            status,
            duration_ms: 340,
            summary: format!("{} · injected from Dev Panel", status.label()),
            detail_output: "Synthetic tool output payload for UI state inspection.".into(),
            expanded: true,
            diff_stats: matches!(kind, ToolKind::Edit | ToolKind::Write).then_some((16, 4)),
            delegated_agent: (kind == ToolKind::SubAgent).then_some(AgentBackend::AcpClaudeCode),
        };

        let active_backend = self.active_agent_backend;
        let timeline = self.timelines.entry(tid).or_default();
        if let Some(TimelineItem::AssistantTurn {
            work_log,
            work_log_collapsed,
            ..
        }) = timeline.last_mut()
        {
            work_log.push(entry);
            *work_log_collapsed = false;
        } else {
            timeline.push(TimelineItem::AssistantTurn {
                id: format!("inj-wl-{}", &Uuid::new_v4().to_string()[..6]),
                model_id: "claude-sonnet-4-5".into(),
                agent_backend: Some(active_backend),
                thinking: None,
                work_log: vec![entry],
                work_log_collapsed: false,
                markdown: "Injected work-log turn from Developer Panel.".into(),
                is_streaming: status == ToolStatus::Running,
                duration_ms: 340,
                tokens_in: 1_200,
                tokens_out: 180,
                cached_tokens: 900,
                cost_usd: 0.004,
            });
        }

        if status == ToolStatus::Running {
            self.set_active_status(SessionStatus::RunningTools);
        }
    }

    pub fn inject_approval(&mut self, tier: ApprovalTier) {
        let tid = self.ensure_active_thread();
        let (target, preview, reason) = match tier {
            ApprovalTier::Standard => (
                "cargo fmt --all && cargo clippy --fix".into(),
                "Formats workspace Rust files and applies 2 safe lint fixes.".into(),
                "Standard supervised approval injected via Developer Panel.".into(),
            ),
            ApprovalTier::HighRisk => (
                "git reset --hard origin/main && rm -rf .worktrees/".into(),
                "DESTRUCTIVE: Discards uncommitted changes and removes all worktrees.".into(),
                "High-risk safety guard banner injected via Developer Panel.".into(),
            ),
        };
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::ApprovalCard {
                id: format!("inj-appr-{}", &Uuid::new_v4().to_string()[..6]),
                tier,
                tool_name: "bash_pty".into(),
                target,
                preview,
                reason,
                resolution: None,
            });
        self.set_active_status(SessionStatus::PendingApproval);
    }

    pub fn inject_ask_user(&mut self) {
        let tid = self.ensure_active_thread();
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::AskUserCard {
                id: format!("inj-ask-{}", &Uuid::new_v4().to_string()[..6]),
                question: "Which diff renderer density should be the default for code reviews?".into(),
                options: vec![
                    QuestionOption {
                        id: "unified".into(),
                        label: "Unified Inline Diff".into(),
                        description: "Compact single-column view ideal for side panels.".into(),
                    },
                    QuestionOption {
                        id: "split".into(),
                        label: "Side-by-Side Split Diff".into(),
                        description: "Old vs New columns with synchronized line numbers.".into(),
                    },
                ],
                multi_select: false,
                selected_ids: vec!["unified".into()],
                custom_note: String::new(),
                submitted: false,
            });
        self.set_active_status(SessionStatus::WaitingUserInput);
    }

    pub fn inject_proposed_plan(&mut self) {
        let tid = self.ensure_active_thread();
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::ProposedPlanCard {
                id: format!("inj-plan-{}", &Uuid::new_v4().to_string()[..6]),
                title: "Injected Plan: Add Daemon WebSocket Live Bridge".into(),
                markdown: "Connect `qioqio-desktop` to `qioqio-daemon --ws` behind a transport trait so mock and real engines swap cleanly.".into(),
                steps: vec![
                    PlanStep {
                        id: "s1".into(),
                        title: "Define `AgentTransport` trait for mock & live WS".into(),
                        completed: true,
                    },
                    PlanStep {
                        id: "s2".into(),
                        title: "Stream daemon `EventEnvelope` deltas into `DesktopStore`".into(),
                        completed: false,
                    },
                ],
                status: PlanStatus::Pending,
            });
        self.set_active_work_mode(WorkMode::Plan);
        self.set_active_status(SessionStatus::PlanReview);
    }

    pub fn inject_checkpoint_and_diff(&mut self) {
        let tid = self.ensure_active_thread();
        let next_turn = self
            .timelines
            .get(&tid)
            .map(|v| {
                v.iter()
                    .filter(|i| matches!(i, TimelineItem::CheckpointMarker { .. }))
                    .count()
                    + 1
            })
            .unwrap_or(1);

        self.timelines
            .entry(tid.clone())
            .or_default()
            .push(TimelineItem::CheckpointMarker {
                id: format!("inj-cp-{}", &Uuid::new_v4().to_string()[..6]),
                turn_index: next_turn,
                git_ref: format!("refs/t3/checkpoints/turn-{next_turn}"),
                files_changed: 3,
                added: 44,
                removed: 9,
                summary: format!("Developer Panel snapshot #{next_turn}"),
            });

        let files = self.diffs.entry(tid.clone()).or_default();
        if files.is_empty() {
            *files = crate::domain::presets::sample_diff_files();
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.diff_added = files.iter().map(|f| f.added).sum();
            t.diff_removed = files.iter().map(|f| f.removed).sum();
        }
        self.selected_diff_file_id = files.first().map(|f| f.id.clone());
        self.right_dock_open = true;
        self.right_dock_tab = RightDockTab::Diff;
    }

    pub fn inject_error_banner(&mut self, kind: ErrorKind) {
        let tid = self.ensure_active_thread();
        let (title, detail) = match kind {
            ErrorKind::RateLimit429 => (
                "HTTP 429 Rate Limit Exceeded".into(),
                "Simulated upstream rate limit. Retry or switch provider failover.".into(),
            ),
            ErrorKind::ContextOverflow => (
                "Context Window Overflow (99%)".into(),
                "Run `/compact` or reduce attached files before dispatching next turn.".into(),
            ),
            ErrorKind::SandboxTimeout => (
                "Sandbox Command Timed Out (30s)".into(),
                "Isolated process exceeded execution budget and was terminated cleanly.".into(),
            ),
            ErrorKind::AuthExpired => (
                "Provider Token Expired (401)".into(),
                "Re-authenticate credentials in Settings -> Models.".into(),
            ),
        };
        self.timelines
            .entry(tid)
            .or_default()
            .push(TimelineItem::ErrorBanner {
                id: format!("inj-err-{}", &Uuid::new_v4().to_string()[..6]),
                error_kind: kind,
                title,
                detail,
                recoverable: true,
                dismissed: false,
            });
        self.set_active_status(SessionStatus::Error);
    }

    pub fn inject_terminal_burst(&mut self) {
        self.terminal_open = true;
        if let Some(term) = self.terminals.get_mut(self.active_terminal_idx) {
            term.inject_mock_build_burst();
        }
    }

    pub fn run_terminal_command(&mut self, cmd: &str) {
        if let Some(term) = self.terminals.get_mut(self.active_terminal_idx) {
            term.execute_mock_command(cmd);
        }
    }

    pub fn add_terminal_tab(&mut self) {
        let idx = self.terminals.len() + 1;
        let cwd = self
            .active_project()
            .map(|p| p.root_path.clone())
            .unwrap_or_else(|| "~/qioqio-harness".into());
        self.terminals.push(EmbeddedTerminal::new(
            format!("term-{idx}"),
            format!("shell #{idx}"),
            cwd,
        ));
        self.active_terminal_idx = self.terminals.len() - 1;
    }

    pub fn close_terminal_tab(&mut self, idx: usize) {
        if self.terminals.len() <= 1 || idx >= self.terminals.len() {
            return;
        }
        self.terminals.remove(idx);
        if self.active_terminal_idx >= self.terminals.len() {
            self.active_terminal_idx = self.terminals.len() - 1;
        }
    }

    pub fn save_config(&mut self) {
        match self.config.save(&self.config_path) {
            Ok(()) => self.push_toast(
                ToastLevel::Success,
                "Saved desktop.toml",
                Some(self.config_path.display().to_string()),
            ),
            Err(err) => self.push_toast(
                ToastLevel::Error,
                "Failed saving TOML config",
                Some(err.to_string()),
            ),
        }
    }

    pub fn reload_config(&mut self) {
        match DesktopConfig::load_or_default(&self.config_path) {
            Ok(cfg) => {
                self.config = cfg;
                self.push_toast(ToastLevel::Info, "Reloaded desktop.toml", None);
            }
            Err(err) => self.push_toast(
                ToastLevel::Error,
                "Failed loading TOML config",
                Some(err.to_string()),
            ),
        }
    }

    pub fn reset_config(&mut self) {
        self.config = DesktopConfig::default();
        self.save_config();
    }

    pub fn reset_database(&mut self) {
        let _ = self.db.reset_all();
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Warning,
            "SQLite tables cleared",
            Some("Click Seed Demo DB or pick a preset to repopulate".into()),
        );
    }

    pub fn seed_database(&mut self) {
        let snap = self.current_snapshot();
        let _ = self.db.seed_snapshot(&snap);
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Success,
            "Persisted workspace to SQLite (rusqlite)",
            None,
        );
    }
}

/// GPUI reactive entity wrapping [`DesktopStore`] and driving Tokio async mock tasks.
pub struct AppState {
    pub store: DesktopStore,
}

impl AppState {
    pub fn new(store: DesktopStore) -> Self {
        Self { store }
    }

    /// Confirms switching agents from an active session: creates a brand-new thread bound to the
    /// target agent in the same workspace, preserves the original thread intact, and automatically
    /// sends the compressed conversation handoff prompt into the new session.
    /// Probes live ACP `session/new` `configOptions` (including available models & default)
    /// for `backend` in the background so the model picker reflects ONLY real models offered by
    /// the installed ACP adapter (never static fallbacks).
    pub fn probe_acp_models_for_backend(
        &mut self,
        backend: AgentBackend,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if backend == AgentBackend::Native || self.store.disable_auto_acp_probe {
            return;
        }
        if self.store.acp_probe_in_flight.contains(&backend) {
            return;
        }
        if !force && self.store.acp_config_options.contains_key(&backend) {
            self.store.sync_active_thread_model_for_acp(backend);
            return;
        }
        let workdir = self
            .store
            .active_workdir()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let rt = self.store.runtime.clone();
        self.store.acp_probe_in_flight.insert(backend);
        self.store.acp_probe_errors.remove(&backend);
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res =
                crate::state::live_turn::probe_acp_backend_config_options(backend, &workdir).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else {
                let _ = weak.update(cx, |this, cx| {
                    this.store.acp_probe_in_flight.remove(&backend);
                    cx.notify();
                });
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.store.acp_probe_in_flight.remove(&backend);
                match res {
                    Ok(options) => {
                        this.store.acp_probe_errors.remove(&backend);
                        this.store.acp_config_options.insert(backend, options);
                        this.store.sync_active_thread_model_for_acp(backend);
                    }
                    Err(err) => {
                        this.store.acp_probe_errors.insert(backend, err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Confirms and executes the pending Undo operation, restoring the prompt + attachments to the
    /// composer and optionally restoring tracked Git files back to the pre-turn checkpoint.
    pub fn confirm_pending_undo(&mut self, cx: &mut Context<Self>) -> Option<RevertedPrompt> {
        let pending = self.store.pending_undo_confirm.take()?;
        if self.store.active_thread_id.as_deref() != Some(pending.thread_id.as_str()) {
            self.store.select_thread(&pending.thread_id);
        }
        let reverted = self.store.revert_thread_to_user_message(&pending.msg_id);
        if pending.revert_files
            && let (Some(turn_idx), Some(git_ref)) =
                (pending.checkpoint_turn, pending.checkpoint_git_ref)
        {
            self.restore_checkpoint_live(turn_idx, git_ref, cx);
        }
        cx.notify();
        reverted
    }

    pub fn confirm_agent_switch_handoff(&mut self, cx: &mut Context<Self>) {
        let Some(req) = self.store.pending_agent_switch.take() else {
            return;
        };
        let handoff_prompt = self.store.build_session_handoff_prompt(
            &req.source_thread_id,
            req.from_backend,
            req.to_backend,
        );
        let src_thread = self
            .store
            .threads
            .iter()
            .find(|t| t.id == req.source_thread_id)
            .cloned();
        let proj_id = src_thread.as_ref().map(|t| t.project_id.clone());
        let carried_mode = src_thread
            .as_ref()
            .map(|t| t.work_mode)
            .unwrap_or(self.store.config.default_work_mode);
        let base_title: String = req.source_title.chars().take(40).collect();
        let new_title = format!("{base_title} · {}", req.to_backend.short_label());

        self.store.active_agent_backend = req.to_backend;
        if req.to_backend != AgentBackend::Native {
            self.store.model_picker_provider = None;
        }
        let new_tid = self.store.create_thread(proj_id, Some(new_title));
        self.store
            .set_thread_agent_backend(&new_tid, req.to_backend);
        self.store.sync_active_thread_model_for_acp(req.to_backend);
        self.store.reconcile_active_reasoning_effort();
        self.probe_acp_models_for_backend(req.to_backend, false, cx);
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == new_tid) {
            t.work_mode = carried_mode;
            let _ = self.store.db.upsert_thread(t);
        }
        self.store.primary_mode = PrimaryMode::Workspace;
        self.store.push_toast(
            ToastLevel::Success,
            format!("Switched to {} in new session", req.to_backend.display_name()),
            Some("Session handoff event recorded with compressed context".to_owned()),
        );
        let maybe_job = self.store.submit_session_handoff(&req, &handoff_prompt);
        cx.notify();
        if let Some(job) = maybe_job {
            self.dispatch_turn_job(job, cx);
        }
    }

    pub fn submit_prompt_and_stream(&mut self, raw_text: String, cx: &mut Context<Self>) {
        let trimmed = raw_text.trim();
        if let Some(cmd) = trimmed.split_whitespace().next() {
            match cmd {
                "/compare" => {
                    let arg = trimmed.strip_prefix("/compare").unwrap_or("").trim().to_owned();
                    self.spawn_parallel_worktree_compare(arg, cx);
                    return;
                }
                "/distill" => {
                    let arg = trimmed.strip_prefix("/distill").unwrap_or("").trim().to_owned();
                    if let Err(err) = self.store.distill_active_thread_to_skill(&arg) {
                        self.store.push_toast(
                            ToastLevel::Warning,
                            "Skill Distill",
                            Some(err),
                        );
                    }
                    cx.notify();
                    return;
                }
                "/checkpoint" => {
                    self.create_checkpoint_live(cx);
                    return;
                }
                "/agent" => {
                    let arg = trimmed.strip_prefix("/agent").unwrap_or("").trim();
                    if let Some(backend) = AgentBackend::from_alias(arg) {
                        if self.store.request_agent_backend_switch(backend) {
                            self.probe_acp_models_for_backend(backend, false, cx);
                        }
                    } else {
                        self.store.push_toast(
                            ToastLevel::Info,
                            format!(
                                "Current agent: {}",
                                self.store.active_agent_backend.display_name()
                            ),
                            Some(
                                "Usage: /agent native|claude|codex|antigravity|zcode|pi"
                                    .to_string(),
                            ),
                        );
                    }
                    cx.notify();
                    return;
                }
                "/daemon" => {
                    self.start_or_connect_qioqiod(cx);
                    return;
                }
                "/doctor" | "/check" => {
                    self.store.primary_mode = PrimaryMode::Settings;
                    self.store.settings_tab = SettingsTab::Environment;
                    self.refresh_env_self_check(cx);
                    cx.notify();
                    return;
                }
                "/status" => {
                    self.refresh_live_git_diff(cx);
                    self.store.refresh_discovered_sessions();
                    if self.store.http_client.gateway_config().is_some() {
                        self.refresh_gateway_control(cx);
                    }
                    let branch = self
                        .store
                        .active_project()
                        .map(|p| p.default_branch.clone())
                        .unwrap_or_else(|| "none".to_string());
                    let gw = if self.store.http_client.gateway_config().is_some() {
                        "Gateway connected"
                    } else {
                        "Gateway offline"
                    };
                    self.store.push_toast(
                        ToastLevel::Info,
                        format!("Workspace status · {branch}"),
                        Some(format!(
                            "{gw} · {} diff file(s) · {} hosted session(s)",
                            self.store.active_diffs().len(),
                            self.store.discovered_sessions.len()
                        )),
                    );
                    cx.notify();
                    return;
                }
                "/commit" => {
                    let msg = trimmed.strip_prefix("/commit").unwrap_or("").trim();
                    if msg.is_empty() {
                        self.store.git_modal_open = true;
                        self.refresh_live_git_diff(cx);
                        cx.notify();
                    } else {
                        self.commit_active_project_live(msg.to_string(), cx);
                    }
                    return;
                }
                _ => {}
            }
        }

        let maybe_job = self.store.submit_composer_text(&raw_text);
        if matches!(trimmed.split_whitespace().next(), Some("/diff"))
            && self.store.right_dock_open
            && self.store.right_dock_tab == RightDockTab::Diff
        {
            self.refresh_live_git_diff(cx);
        }
        if matches!(
            trimmed.split_whitespace().next(),
            Some("/terminal" | "/term")
        ) && self.store.terminal_open
        {
            self.ensure_active_terminal_pty(cx);
        }
        cx.notify();

        if let Some(job) = maybe_job {
            self.dispatch_turn_job(job, cx);
        }
    }

    fn dispatch_turn_job(&mut self, job: (String, String, String), cx: &mut Context<Self>) {
        let (thread_id, turn_id, prompt) = job;
        {
            // Priority 1: Attached live `qioqiod` HarnessSessionBridge IPC
            if let Some(bridge) = self.store.active_harness_bridge.clone() {
                if let Err(err) = bridge.send_follow_up(prompt, Vec::new()) {
                    self.store.push_toast(
                        ToastLevel::Error,
                        "Harness Follow-Up Failed",
                        Some(err.to_string()),
                    );
                    cx.notify();
                }
                return;
            }

            // Priority 2: Real local `qioqio-harness` subprocess (never silently fall back to mock
            // replies for real users; when no local project is open yet, run in a real scratch dir).
            let use_mock_only = self.store.config.use_in_memory_db
                && std::env::var("QIOQIO_DESKTOP_LIVE_HARNESS").is_err();
            if !use_mock_only {
                if let Some(harness_bin) = find_qioqio_harness_bin() {
                    let workdir = self.store.active_workdir().unwrap_or_else(|| {
                        let scratch = DesktopConfig::desktop_home_dir().join("scratch");
                        let _ = std::fs::create_dir_all(&scratch);
                        scratch
                    });
                    let rt = self.store.runtime.clone();
                    let (raw_model_id, work_mode, active_effort) = self
                        .store
                        .active_thread()
                        .map(|t| (t.model_id.clone(), t.work_mode, t.reasoning_effort))
                        .unwrap_or_else(|| {
                            (
                                self.store.config.default_model_id.clone(),
                                self.store.config.default_work_mode,
                                self.store.config.default_reasoning_effort,
                            )
                        });
                    // Resolve provider, model, and supported reasoning effort for Native (`QioQio`) vs ACP turns:
                    // - Native: prefer the ready Gateway provider matching the chosen model (or any
                    //   ready Keychain/local Gateway provider when on the untouched default), and only
                    //   forward `--effort` when `supported_reasoning_efforts` confirms support.
                    // - ACP: only forward `--model` when it belongs to the active ACP adapter's live
                    //   model list, and omit `--provider` / Native `--effort`.
                    let active_backend = self.store.active_agent_backend;
                    let (provider, model_id, effort, mut extra_env) =
                        if active_backend == AgentBackend::Native {
                            let route = self.store.resolve_native_harness_route(&raw_model_id);
                            let eff = supported_reasoning_efforts(
                                active_backend,
                                route.model_id.as_deref().unwrap_or(&raw_model_id),
                                &[],
                            )
                            .map(|sup| {
                                let chosen = if sup.levels.contains(&active_effort) {
                                    active_effort
                                } else {
                                    sup.default
                                };
                                chosen.as_cli_arg().to_owned()
                            });
                            (route.provider, route.model_id, eff, route.extra_env)
                        } else {
                            let dynamic = self.store.dynamic_acp_models_for_active_backend();
                            let acp_model = dynamic
                                .iter()
                                .any(|c| c.value == raw_model_id)
                                .then_some(raw_model_id);
                            (None, acp_model, None, Vec::new())
                        };
                    extra_env.extend(self.store.live_turn_env_overrides.iter().cloned());
                    let effective_prompt = match work_mode {
                        WorkMode::Plan => format!(
                            "[Mode: Plan — inspect and propose a concrete plan before modifying files]\n\n{prompt}"
                        ),
                        WorkMode::Act | WorkMode::Auto => prompt,
                    };
                    let executor = active_backend.executor_flag().map(str::to_string);
                    let safe_tid: String = thread_id
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    let session_dir = DesktopConfig::desktop_home_dir()
                        .join("sessions")
                        .join(if safe_tid.is_empty() {
                            "default"
                        } else {
                            &safe_tid
                        });
                    if self.store.config.auto_checkpoint
                        && detect_git_branch(&workdir).is_some()
                        && let Ok(cp) = git_create_checkpoint(&workdir)
                    {
                        let turn_idx = self
                            .store
                            .timelines
                            .get(&thread_id)
                            .map(|v| {
                                v.iter()
                                    .filter(|i| matches!(i, TimelineItem::CheckpointMarker { .. }))
                                    .count()
                                    + 1
                            })
                            .unwrap_or(1);
                        let marker = TimelineItem::CheckpointMarker {
                            id: format!("cp-{}", Uuid::new_v4()),
                            turn_index: turn_idx,
                            git_ref: cp.git_ref,
                            files_changed: cp.files_changed,
                            added: cp.added,
                            removed: cp.removed,
                            summary: format!(
                                "Auto-checkpoint before turn ({} file(s) changed)",
                                cp.files_changed
                            ),
                        };
                        if let Some(items) = self.store.timelines.get_mut(&thread_id) {
                            let insert_pos = items.len().saturating_sub(2);
                            items.insert(insert_pos, marker);
                        }
                    }
                    let adaptive_plugins = self.store.config.adaptive_plugin_routing;
                    let (handle, mut rx) = spawn_live_harness_turn(
                        &rt,
                        LiveTurnRequest {
                            harness_bin,
                            workdir,
                            thread_id,
                            turn_id,
                            prompt: effective_prompt,
                            provider,
                            model_id,
                            effort,
                            executor,
                            session_dir: Some(session_dir),
                            mock_script: None,
                            adaptive_plugins,
                            extra_env,
                        },
                    );
                    self.store.active_live_turn = Some(handle);
                    let weak = cx.entity().downgrade();
                    cx.spawn(async move |_, cx| {
                        while let Some(ev) = rx.recv().await {
                            let is_complete = matches!(ev, LiveTurnEvent::TurnComplete { .. });
                            let ok = weak.update(cx, |this, cx| {
                                this.store.apply_live_turn_event(ev);
                                if is_complete {
                                    this.refresh_live_git_diff(cx);
                                }
                                cx.notify();
                            });
                            if ok.is_err() {
                                break;
                            }
                        }
                    })
                    .detach();
                    return;
                } else if !DesktopConfig::dev_mock_enabled() {
                    self.store.apply_live_turn_event(LiveTurnEvent::TurnError {
                        thread_id,
                        turn_id,
                        message: "qioqio-harness binary not found next to QioQio.app or on PATH. Rebuild with ./gateway/packaging/build-app.sh or set QIOQIO_HARNESS_BIN.".to_owned(),
                    });
                    cx.notify();
                    return;
                }
            }

            // Priority 3: Deterministic offline mock stream (ONLY for QIOQIO_DEV_MOCK=1 or in-memory tests)
            let (rt, generation, delay_ms) = (
                self.store.runtime.clone(),
                self.store.sim_generation,
                self.store.config.mock_stream_delay_ms,
            );
            let mut rx = spawn_mock_turn_stream(
                &rt,
                generation,
                thread_id,
                turn_id,
                prompt,
                delay_ms,
            );
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Some(delta) = rx.recv().await {
                    let ok = weak.update(cx, |this, cx| {
                        this.store.apply_stream_delta(delta);
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    /// Inspects the active project's real local Git repository on a background thread and updates
    /// `DiffPanel` hunks, file counts, branch name, local branches, and `@file` workspace index.
    pub fn refresh_live_git_diff(&self, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(dir) = self.store.active_workdir() else {
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let snap = inspect_workspace_git(&dir);
            let files = list_workspace_files(&dir, 500);
            let branches = git_list_branches(&dir);
            let _ = tx.send((snap, files, branches));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((snap, files, branches)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.apply_git_snapshot(&tid, snap);
                    this.store.workspace_files = files;
                    this.store.git_branches = branches;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Stages or unstages an individual unified diff hunk via `git apply --cached [--reverse]`,
    /// falling back to in-memory toggle for virtual demo presets.
    pub fn toggle_hunk_staged_live(
        &mut self,
        file_id: String,
        hunk_id: String,
        cx: &mut Context<Self>,
    ) {
        let maybe_real = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .filter(|d| detect_git_branch(d).is_some());
        let maybe_target = self
            .store
            .active_diffs()
            .iter()
            .find(|f| f.id == file_id)
            .and_then(|f| {
                f.hunks
                    .iter()
                    .find(|h| h.id == hunk_id)
                    .map(|h| (f.path.clone(), h.clone(), h.staged))
            });

        let (Some(dir), Some((rel_path, hunk, was_staged))) = (maybe_real, maybe_target) else {
            self.store.toggle_hunk_staged(&file_id, &hunk_id);
            cx.notify();
            return;
        };

        let rt = self.store.runtime.clone();
        let path_for_toast = rel_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_stage_hunk(&dir, &rel_path, &hunk, was_staged);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.toggle_hunk_staged(&file_id, &hunk_id);
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                if was_staged {
                                    "Unstaged hunk"
                                } else {
                                    "Staged hunk"
                                },
                                Some(path_for_toast),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Hunk stage operation failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Spawns 2 isolated Git Worktree threads for the active real Git project and dispatches
    /// the same prompt in parallel to two distinct local backends (for side-by-side Diff compare).
    pub fn spawn_parallel_worktree_compare(&mut self, raw_prompt: String, cx: &mut Context<Self>) {
        let prompt = raw_prompt.trim().to_owned();
        if prompt.is_empty() {
            self.store.push_toast(
                ToastLevel::Info,
                "Usage: /compare <prompt>",
                Some("Dispatches one prompt in parallel across 2 isolated Git worktree threads.".into()),
            );
            cx.notify();
            return;
        }
        let Some((proj_id, proj_name, repo_dir)) = self.store.active_project().and_then(|p| {
            let d = resolve_existing_dir(&p.root_path)?;
            detect_git_branch(&d)?;
            Some((p.id.clone(), p.name.clone(), d))
        }) else {
            self.store.push_toast(
                ToastLevel::Warning,
                "Open a local Git project first",
                Some("Parallel Worktree compare requires a local Git repository.".into()),
            );
            cx.notify();
            return;
        };
        let Some(harness_bin) = find_qioqio_harness_bin() else {
            self.store.push_toast(
                ToastLevel::Error,
                "qioqio-harness binary not found",
                None,
            );
            cx.notify();
            return;
        };

        let first = self.store.active_agent_backend;
        let second = self
            .store
            .local_acp_backends
            .iter()
            .find(|b| b.backend != first && (b.installed || b.via_npx_fallback))
            .map(|b| b.backend)
            .unwrap_or(if first == AgentBackend::Native {
                AgentBackend::AcpZcode
            } else {
                AgentBackend::Native
            });

        let pair = [first, second];
        let proj_slug: String = proj_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let stamp = Uuid::new_v4().to_string()[..6].to_owned();
        let prefix = self.store.config.worktree_prefix.clone();

        for (slot, backend) in pair.into_iter().enumerate() {
            let tid = format!("cmp-{stamp}-{}", slot + 1);
            let branch = format!("{prefix}cmp-{stamp}-{}", backend.short_label().to_ascii_lowercase());
            let safe_branch: String = branch
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
                .collect();
            let wt_path = DesktopConfig::desktop_home_dir()
                .join("worktrees")
                .join(&proj_slug)
                .join(&safe_branch);

            let wt_res = git_worktree_add(&repo_dir, &branch, &wt_path);
            let Ok(created_wt) = wt_res else {
                if let Err(err) = wt_res {
                    self.store.push_toast(
                        ToastLevel::Error,
                        format!("Worktree setup failed ({})", backend.short_label()),
                        Some(err),
                    );
                }
                continue;
            };

            let title = format!(
                "[Compare · {}] {}",
                backend.short_label(),
                prompt.chars().take(36).collect::<String>()
            );
            let now = Utc::now().format("%H:%M").to_string();
            let thread = Thread {
                id: tid.clone(),
                project_id: proj_id.clone(),
                title,
                status: SessionStatus::Streaming,
                work_mode: self.store.config.default_work_mode,
                model_id: self.store.effective_turn_model_id(&tid, backend),
                agent_backend: backend,
                reasoning_effort: self.store.config.default_reasoning_effort,
                workspace_strategy: WorkspaceStrategy::Worktree {
                    branch: branch.clone(),
                    path: created_wt.display().to_string(),
                },
                pinned: false,
                unread: true,
                diff_added: 0,
                diff_removed: 0,
                context_used_tokens: 0,
                context_limit_tokens: 200_000,
                updated_at: now.clone(),
                last_activity_ms: Utc::now().timestamp_millis(),
                pinned_at_ms: 0,
            };
            let turn_model_id = thread.model_id.clone();
            let _ = self.store.db.upsert_thread(&thread);
            self.store.threads.insert(0, thread);
            self.store.thread_backends.insert(tid.clone(), backend);
            let turn_id = format!("turn-{}", Uuid::new_v4());
            let items = vec![
                TimelineItem::UserMessage {
                    id: format!("msg-{}", Uuid::new_v4()),
                    text: prompt.clone(),
                    chips: Vec::new(),
                    timestamp: now,
                },
                TimelineItem::AssistantTurn {
                    id: turn_id.clone(),
                    model_id: turn_model_id,
                    agent_backend: Some(backend),
                    thinking: Some(ThinkingBlock {
                        duration_ms: 0,
                        text: String::new(),
                        expanded: false,
                        is_active: true,
                    }),
                    work_log: Vec::new(),
                    work_log_collapsed: false,
                    markdown: String::new(),
                    is_streaming: true,
                    tokens_in: 0,
                    tokens_out: 0,
                    cached_tokens: 0,
                    cost_usd: 0.0,
                    duration_ms: 0,
                },
            ];
            self.store.timelines.insert(tid.clone(), items);
            if slot == 0 {
                self.store.select_thread(&tid);
            }

            let session_dir = DesktopConfig::desktop_home_dir()
                .join("sessions")
                .join(&tid);
            let adaptive_plugins = self.store.config.adaptive_plugin_routing;
            let (race_provider, race_model_id, race_effort, mut race_env) =
                if backend == AgentBackend::Native {
                    let raw_m = self.store.config.default_model_id.clone();
                    let route = self.store.resolve_native_harness_route(&raw_m);
                    let eff = supported_reasoning_efforts(
                        backend,
                        route.model_id.as_deref().unwrap_or(&raw_m),
                        &[],
                    )
                    .map(|s| s.default.as_cli_arg().to_owned());
                    (route.provider, route.model_id, eff, route.extra_env)
                } else {
                    (None, None, None, Vec::new())
                };
            race_env.extend(self.store.live_turn_env_overrides.iter().cloned());
            let (_handle, mut rx) = spawn_live_harness_turn(
                &self.store.runtime,
                LiveTurnRequest {
                    harness_bin: harness_bin.clone(),
                    workdir: created_wt,
                    thread_id: tid,
                    turn_id,
                    prompt: prompt.clone(),
                    provider: race_provider,
                    model_id: race_model_id,
                    effort: race_effort,
                    executor: backend.executor_flag().map(str::to_owned),
                    session_dir: Some(session_dir),
                    mock_script: None,
                    adaptive_plugins,
                    extra_env: race_env,
                },
            );
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Some(ev) = rx.recv().await {
                    let is_complete = matches!(ev, LiveTurnEvent::TurnComplete { .. });
                    let ok = weak.update(cx, |this, cx| {
                        this.store.apply_live_turn_event(ev);
                        if is_complete {
                            this.refresh_live_git_diff(cx);
                        }
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        self.store.push_toast(
            ToastLevel::Success,
            format!(
                "Parallel Compare Launched: {} vs {}",
                first.short_label(),
                second.short_label()
            ),
            Some("Switch between the 2 Worktree threads to compare Diffs and merge the winner.".into()),
        );
        cx.notify();
    }

    /// Toggles the active thread between `Current checkout` and a real isolated Git Worktree.
    pub fn toggle_workspace_strategy_live(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let is_currently_worktree = self
            .store
            .active_thread()
            .is_some_and(|t| t.workspace_strategy.is_worktree());
        if is_currently_worktree {
            self.store.toggle_workspace_strategy();
            self.store.sync_terminal_cwd_to_active_project();
            self.refresh_live_git_diff(cx);
            cx.notify();
            return;
        }
        let Some((repo_dir, proj_name)) = self.store.active_project().and_then(|p| {
            let d = resolve_existing_dir(&p.root_path)?;
            detect_git_branch(&d)?;
            Some((d, p.name.clone()))
        }) else {
            self.store.toggle_workspace_strategy();
            cx.notify();
            return;
        };

        let slug: String = tid
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(10)
            .collect();
        let proj_slug: String = proj_name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let branch = format!("{}{}", self.store.config.worktree_prefix, slug);
        let safe_branch: String = branch
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
            .collect();
        let wt_path = DesktopConfig::desktop_home_dir()
            .join("worktrees")
            .join(proj_slug)
            .join(safe_branch);
        let rt = self.store.runtime.clone();
        let branch_clone = branch.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_add(&repo_dir, &branch_clone, &wt_path);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(created_path) => {
                            let path_str = created_path.display().to_string();
                            if let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid) {
                                t.workspace_strategy = WorkspaceStrategy::Worktree {
                                    branch: branch.clone(),
                                    path: path_str.clone(),
                                };
                                let _ = this.store.db.upsert_thread(t);
                            }
                            this.store.sync_terminal_cwd_to_active_project();
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Worktree ready ({branch})"),
                                Some(path_str),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Git Worktree Failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Merges the active thread's Git Worktree branch cleanly into the project's base checkout.
    pub fn merge_active_worktree_live(&mut self, cx: &mut Context<Self>) {
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
        else {
            return;
        };
        let Some(WorkspaceStrategy::Worktree { branch, .. }) =
            self.store.active_thread().map(|t| t.workspace_strategy.clone())
        else {
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_merge_into_base(&repo_dir, &branch);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(msg) => {
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(ToastLevel::Success, "Worktree Merged", Some(msg));
                        }
                        Err(err) => {
                            this.store.push_toast(ToastLevel::Error, "Worktree Merge Failed", Some(err));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Removes the active thread's isolated Git Worktree from disk and switches the thread back to Local.
    pub fn remove_active_worktree_live(&mut self, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
        else {
            return;
        };
        let Some(WorkspaceStrategy::Worktree { path, branch }) =
            self.store.active_thread().map(|t| t.workspace_strategy.clone())
        else {
            return;
        };
        let wt_path = resolve_existing_dir(&path).unwrap_or_else(|| repo_dir.join(&path));
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_remove(&repo_dir, &wt_path);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            if let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid) {
                                t.workspace_strategy = WorkspaceStrategy::Local;
                                let _ = this.store.db.upsert_thread(t);
                            }
                            this.store.sync_terminal_cwd_to_active_project();
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Info,
                                format!("Removed worktree ({branch})"),
                                None,
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Remove Worktree Failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Pushes the active project's current branch and creates a PR via non-blocking `gh`
    /// (falling back to copying/reporting the GitHub/GitLab compare PR URL when `gh` is unavailable).
    pub fn push_and_create_pr_live(&mut self, title: String, cx: &mut Context<Self>) {
        let Some(dir) = self
            .store
            .active_workdir()
            .filter(|d| detect_git_branch(d).is_some())
        else {
            self.store.push_toast(
                ToastLevel::Warning,
                "No local Git repository",
                Some("Open a local Git project before pushing or creating a PR.".into()),
            );
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_push_and_smart_pr(&dir, &title);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(outcome) => {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                outcome.url.clone(),
                            ));
                            let heading = if outcome.created_via_gh {
                                format!("Pull Request Created ({})", outcome.branch)
                            } else {
                                format!("Branch Pushed · PR URL Copied ({})", outcome.branch)
                            };
                            this.store.push_toast(
                                ToastLevel::Success,
                                heading,
                                Some(outcome.url),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Push / PR Failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Clones a remote Git URL (or `owner/repo`) into `~/qioqio-workspaces/<repo>` and adds it as a Project.
    pub fn clone_git_repo_live(&self, raw_url: String, cx: &mut Context<Self>) {
        let dest_parent = std::env::var("QIOQIO_WORKSPACES_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| std::env::temp_dir())
                    .join("qioqio-workspaces")
            });
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_clone_repo(&raw_url, &dest_parent);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(cloned_dir) => {
                            this.store.add_project_from_path(&cloned_dir);
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                "Repository Cloned",
                                Some(cloned_dir.display().to_string()),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Git Clone Failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Switches the active real Git repository to `branch` and refreshes diffs/branches.
    pub fn checkout_branch_live(&mut self, branch: String, cx: &mut Context<Self>) {
        let Some(dir) = self
            .store
            .active_workdir()
            .filter(|d| detect_git_branch(d).is_some())
        else {
            return;
        };
        let rt = self.store.runtime.clone();
        let branch_clone = branch.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_checkout_branch(&dir, &branch_clone);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Switched branch to {branch}"),
                                None,
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Failed switching to {branch}"),
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Toggles staging for a diff file: executes real `git add` / `git reset` on local repos
    /// and refreshes the live Git snapshot; falls back to in-memory toggle for demo presets.
    pub fn toggle_diff_file_staged_live(&mut self, file_id: String, cx: &mut Context<Self>) {
        let maybe_real = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .filter(|d| detect_git_branch(d).is_some());
        let maybe_file = self
            .store
            .active_diffs()
            .iter()
            .find(|f| f.id == file_id)
            .map(|f| (f.path.clone(), !f.staged));

        let (Some(dir), Some((rel_path, next_staged))) = (maybe_real, maybe_file) else {
            self.store.toggle_diff_file_staged(&file_id);
            cx.notify();
            return;
        };

        let rt = self.store.runtime.clone();
        let path_for_toast = rel_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_stage_file(&dir, &rel_path, next_staged);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!(
                                    "Failed {} {path_for_toast}",
                                    if next_staged { "staging" } else { "unstaging" }
                                ),
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Executes a real `git commit -m <message>` on a local Git repo (auto-staging all changes
    /// if nothing is currently staged), or preserves mock toast behavior on virtual demo presets.
    pub fn commit_active_project_live(&mut self, raw_message: String, cx: &mut Context<Self>) {
        let title = if raw_message.trim().is_empty() {
            "feat(desktop): workspace update".to_string()
        } else {
            raw_message.trim().to_string()
        };
        let maybe_real = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .filter(|d| detect_git_branch(d).is_some());

        let Some(dir) = maybe_real else {
            self.store.git_modal_open = false;
            self.store.push_toast(
                ToastLevel::Success,
                "Committed (demo preset)",
                Some(title),
            );
            cx.notify();
            return;
        };

        let rt = self.store.runtime.clone();
        let msg_clone = title.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_commit_staged(&dir, &msg_clone, true);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(sha) => {
                            this.store.git_modal_open = false;
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Committed {sha}"),
                                Some(title),
                            );
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Git commit failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Ensures the active terminal tab has a live persistent interactive PTY shell (`$SHELL`)
    /// when its `cwd` exists on disk, draining raw PTY output bytes into `alacritty_terminal`.
    pub fn ensure_active_terminal_pty(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        let rt = self.store.runtime.clone();
        let started = self.store.terminals.get_mut(idx).and_then(|term| {
            let term_id = term.id.clone();
            term.start_pty_session(&rt).map(|rx| (term_id, rx))
        });

        if let Some((term_id, mut rx)) = started {
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Some(chunk) = rx.recv().await {
                    let ok = weak.update(cx, |this, cx| {
                        if let Some(term) = this
                            .store
                            .terminals
                            .iter_mut()
                            .find(|t| t.id == term_id)
                        {
                            term.feed_bytes(&chunk);
                        }
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
                let _ = weak.update(cx, |_, cx| {
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
        }
    }

    pub fn add_terminal_tab_live(&mut self, cx: &mut Context<Self>) {
        self.store.add_terminal_tab();
        self.ensure_active_terminal_pty(cx);
        cx.notify();
    }

    pub fn restart_active_terminal_pty(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get_mut(idx) {
            term.stop_pty();
            term.clear();
        }
        self.ensure_active_terminal_pty(cx);
        cx.notify();
    }

    pub fn send_terminal_pty_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.ensure_active_terminal_pty(cx);
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get(idx) {
            let _ = term.write_pty_bytes(bytes);
        }
    }

    pub fn send_terminal_ctrl_c(&mut self, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        if let Some(term) = self.store.terminals.get(idx)
            && term.send_ctrl_c()
        {
            cx.notify();
        }
    }

    /// Executes a command in the active embedded terminal: uses the persistent interactive PTY
    /// shell (`rightkit-pty` + `$SHELL`) when `cwd` exists on disk, falling back to mock shell
    /// commands only for virtual demo paths.
    pub fn run_terminal_command_live(&mut self, raw_cmd: String, cx: &mut Context<Self>) {
        let idx = self.store.active_terminal_idx;
        let is_real_dir = self
            .store
            .terminals
            .get(idx)
            .and_then(|t| resolve_existing_dir(&t.cwd))
            .is_some();

        if !is_real_dir {
            self.store.run_terminal_command(&raw_cmd);
            cx.notify();
            return;
        }

        self.ensure_active_terminal_pty(cx);
        let trimmed = raw_cmd.trim();
        if let Some(term) = self.store.terminals.get_mut(idx) {
            if trimmed == "clear" || trimmed == "cls" {
                term.clear();
                let _ = term.send_pty_line("clear");
            } else {
                let _ = term.send_pty_line(&raw_cmd);
            }
        }
        cx.notify();

        if !trimmed.is_empty() {
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(750))
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    this.refresh_live_git_diff(cx);
                });
            })
            .detach();
        }
    }

    pub fn run_http_probe(&self, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.probe_health().await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(resp) => {
                            let level = if resp.ok {
                                ToastLevel::Success
                            } else {
                                ToastLevel::Warning
                            };
                            this.store.last_http_error = None;
                            this.store.push_toast(
                                level,
                                format!("HTTP {} ({}ms)", resp.status, resp.latency_ms),
                                Some(resp.message.clone()),
                            );
                            this.store.last_http_probe = Some(resp);
                        }
                        Err(err) => {
                            this.store.last_http_probe = None;
                            this.store.last_http_error = Some(err.to_string());
                            this.store.push_toast(
                                ToastLevel::Error,
                                "HTTP Probe Failed",
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn set_http_mode(&mut self, mode: MockHttpMode, cx: &mut Context<Self>) {
        self.store.http_client.set_mode(mode);
        self.store.push_toast(
            ToastLevel::Info,
            format!("Mock HTTP: {}", mode.label()),
            None,
        );
        cx.notify();
    }

    /// Configures a live `qioqiod` Gateway Control API endpoint (`None` returns to mock mode).
    pub fn configure_gateway_endpoint(
        &mut self,
        base_url: Option<String>,
        token_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.store.config.gateway_base_url = base_url;
        self.store.config.gateway_token_path = token_path;
        let resolved = self.store.config.resolve_gateway_endpoint();
        let label = resolved
            .as_ref()
            .map(|c| c.base_url.clone())
            .unwrap_or_else(|| "Mock Transport".to_owned());
        self.store.http_client.configure_gateway(resolved);
        self.store.push_toast(
            ToastLevel::Info,
            format!("Gateway target: {label}"),
            None,
        );
        cx.notify();
    }

    /// Refreshes live provider list, subscriptions, model catalog, typed usage report,
    /// and recent request logs from `qioqiod` Gateway Control API.
    pub fn refresh_gateway_providers(&self, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let providers = client.list_providers().await;
            let subscriptions = client.list_subscriptions().await;
            let catalog = client.list_model_catalog().await;
            let usage_report = client.fetch_usage_report().await;
            let recent_requests = client.fetch_recent_requests(30).await;
            let _ = tx.send((providers, subscriptions, catalog, usage_report, recent_requests));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((providers_res, subs_res, catalog_res, usage_res, requests_res)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match providers_res {
                        Ok(list) => {
                            if let Some(sel) = &this.store.selected_provider_id
                                && !list.iter().any(|p| &p.id == sel)
                            {
                                this.store.selected_provider_id = None;
                            }
                            this.store.live_providers = list;
                            this.store.live_providers_error = None;
                        }
                        Err(err) => {
                            this.store.live_providers_error = Some(err.to_string());
                        }
                    }
                    if let Ok(subs) = subs_res {
                        this.store.live_subscriptions = subs;
                    }
                    if let Ok(models) = catalog_res {
                        this.store.live_model_catalog = models;
                    }
                    match usage_res {
                        Ok(report) => {
                            this.store.live_usage = serde_json::to_value(&report).ok();
                            this.store.live_usage_report = Some(report);
                            this.store.live_usage_error = None;
                        }
                        Err(err) => {
                            this.store.live_usage_error = Some(err.to_string());
                        }
                    }
                    if let Ok(page) = requests_res {
                        this.store.live_recent_requests = page.requests;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Switches to (or creates) a thread for a discovered `qioqiod` Harness session and attaches via local IPC.
    pub fn attach_discovered_session(
        &mut self,
        session_id: String,
        ipc_target: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev) = self.store.active_harness_bridge.take() {
            let _ = prev.detach();
        }
        self.store.ensure_live_session_thread(&session_id);
        self.store.config.harness_ipc_target = Some(ipc_target.clone());
        cx.notify();
        let endpoint = qioqio_daemon::IpcEndpoint::from_target_string(&ipc_target);
        self.connect_harness_session(qioqio_daemon::AttachTarget::Ipc(endpoint), None, cx);
    }

    /// Refreshes Gateway runtime status, canonical routing rules, and pending capability approvals.
    pub fn refresh_gateway_control(&self, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let status = client.fetch_runtime_status().await;
            let rules = client.list_rules().await;
            let approvals = client.list_capability_approvals().await;
            let _ = tx.send((status, rules, approvals));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((status_res, rules_res, approvals_res)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let mut first_err: Option<String> = None;
                    match status_res {
                        Ok(st) => this.store.live_runtime_status = Some(st),
                        Err(e) => first_err = Some(e.to_string()),
                    }
                    match rules_res {
                        Ok(rules) => this.store.live_rules = rules,
                        Err(e) if first_err.is_none() => first_err = Some(e.to_string()),
                        Err(_) => {}
                    }
                    match approvals_res {
                        Ok(snap) => {
                            this.store.live_gateway_approvals = snap.pending;
                            this.store.live_gateway_approval_history = snap.recent;
                        }
                        Err(e) if first_err.is_none() => first_err = Some(e.to_string()),
                        Err(_) => {}
                    }
                    this.store.live_gateway_control_error = first_err;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Writes a provider API key directly to the daemon's OS Keychain (`PUT /api/providers/{id}/key`).
    pub fn put_gateway_provider_key(&self, provider_id: String, key: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.put_provider_key(&pid, &key).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Stored API key for '{provider_id}' in Keychain"),
                                None,
                            );
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Failed storing key for '{provider_id}'"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Deletes a provider API key from the daemon's OS Keychain (`DELETE /api/providers/{id}/key`).
    pub fn delete_gateway_provider_key(&self, provider_id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_provider_key(&pid).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Info,
                                format!("Cleared Keychain key for '{provider_id}'"),
                                None,
                            );
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Failed clearing key for '{provider_id}'"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Enables or disables a Gateway provider (`PATCH /api/providers/{id}`).
    pub fn toggle_gateway_provider(
        &self,
        provider_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.set_provider_enabled(&pid, enabled).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => this.refresh_gateway_providers(cx),
                        Err(err) => this.store.push_toast(
                            ToastLevel::Error,
                            format!("Failed updating '{provider_id}'"),
                            Some(err.to_string()),
                        ),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Tests live upstream connectivity or discovers models for a provider.
    pub fn test_gateway_provider(
        &self,
        provider_id: String,
        discover_only: bool,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = if discover_only {
                client.discover_provider_models(&pid).await
            } else {
                client.test_provider(&pid, None).await
            };
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(res) => {
                            let ok = res.ok;
                            let detail = res.error.clone().or_else(|| {
                                res.latency_ms.map(|ms| format!("Latency {:.0} ms", ms))
                            });
                            this.store.provider_test_results.insert(provider_id.clone(), res);
                            this.store.push_toast(
                                if ok {
                                    ToastLevel::Success
                                } else {
                                    ToastLevel::Warning
                                },
                                if ok {
                                    format!("Provider '{provider_id}' reachable")
                                } else {
                                    format!("Provider '{provider_id}' test failed")
                                },
                                detail,
                            );
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Provider '{provider_id}' test failed"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Runs live routing policy dry-run (`POST /api/rules/dry-run`).
    pub fn run_gateway_dry_run(&self, host: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let clean_host = if host.trim().is_empty() {
            "api.anthropic.com".to_owned()
        } else {
            host.trim().to_owned()
        };
        let input = qioqio_contract::api::DryRunInput {
            app_stable_key: None,
            host: clean_host,
            port: 443,
            path: Some("/v1/messages".to_owned()),
            method: Some("POST".to_owned()),
            ingress_mode: qioqio_contract::api::IngressMode::SystemProxy,
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.dry_run_rule(&input).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(decision) => {
                            this.store.live_dry_run_result = Some(decision);
                            this.store.live_dry_run_error = None;
                        }
                        Err(err) => {
                            this.store.live_dry_run_error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Refreshes all live Integrations surfaces (External Agents, Skills/MCP, Browser Extension, Endpoints/Bypass).
    pub fn refresh_gateway_integrations(&self, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let agents = client.list_discovered_agents().await;
            let caps = client.fetch_capabilities_snapshot().await;
            let pairs = client.list_extension_pair_pending().await;
            let endpoints = client.list_endpoints().await;
            let bypass = client.fetch_bypass().await;
            let _ = tx.send((agents, caps, pairs, endpoints, bypass));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((agents_res, caps_res, pairs_res, endpoints_res, bypass_res)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let mut first_err: Option<String> = None;
                    match agents_res {
                        Ok(v) => this.store.live_agents = v,
                        Err(e) => first_err = Some(e.to_string()),
                    }
                    match caps_res {
                        Ok(v) => this.store.live_capabilities = Some(v),
                        Err(e) if first_err.is_none() => first_err = Some(e.to_string()),
                        Err(_) => {}
                    }
                    if let Ok(v) = pairs_res {
                        this.store.live_extension_pairs = v;
                    }
                    if let Ok(v) = endpoints_res {
                        this.store.live_endpoints = v;
                    }
                    if let Ok(v) = bypass_res {
                        this.store.live_bypass = Some(v);
                    }
                    this.store.live_integrations_error = first_err;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Triggers a live Capabilities scan (`POST /api/capabilities/scan`).
    pub fn scan_gateway_capabilities(&self, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.scan_capabilities().await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(snap) => {
                            let count = snap.skills.len() + snap.mcp_servers.len();
                            this.store.live_capabilities = Some(snap);
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Scanned {count} capabilities"),
                                None,
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Capability scan failed",
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Approves or rejects a Browser Extension pairing request.
    pub fn decide_extension_pair(&self, pair_id: String, approve: bool, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = pair_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.decide_extension_pair(&pid, approve).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                if approve {
                                    "Browser extension paired"
                                } else {
                                    "Browser extension request rejected"
                                },
                                None,
                            );
                            this.refresh_gateway_integrations(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Extension pairing action failed",
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Runs live `qioqio-harness doctor --json` and updates Desktop's unified diagnostics state.
    pub fn run_harness_doctor(&mut self, cx: &mut Context<Self>) {
        self.store.live_harness_doctor_error = None;
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(run_harness_doctor_blocking());
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(snap) => {
                            this.store.live_harness_doctor = Some(snap);
                        }
                        Err(err) => {
                            this.store.live_harness_doctor_error = Some(err);
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Attaches GPUI Desktop to a remote `qioqio-daemon --ws` / `qioqiod` WebSocket endpoint.
    pub fn attach_remote_ws_session(
        &mut self,
        ws_url: String,
        token: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let trimmed = ws_url.trim().to_owned();
        if !trimmed.starts_with("ws://") && !trimmed.starts_with("wss://") {
            self.store.push_toast(
                ToastLevel::Warning,
                "Invalid WebSocket URL",
                Some("Expected ws://... or wss://... remote daemon endpoint".into()),
            );
            cx.notify();
            return;
        }
        let target = qioqio_daemon::AttachTarget::WebSocket { url: trimmed };
        let clean_token = token.filter(|t| !t.trim().is_empty());
        self.connect_harness_session(target, clean_token, cx);
    }

    /// Runs live `qioqiod` self-diagnostics (`POST /api/diagnostics/checks`).
    pub fn run_gateway_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.store.live_diagnostics_running = true;
        self.store.live_diagnostics_error = None;
        cx.notify();
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.run_diagnostics_checks().await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.live_diagnostics_running = false;
                    match result {
                        Ok(checks) => {
                            this.store.live_diagnostics_checks = checks;
                        }
                        Err(err) => {
                            this.store.live_diagnostics_error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Executes an explicit system proxy action (`restore` or `retake`) via live `qioqiod`.
    pub fn run_gateway_proxy_action(&self, restore: bool, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.proxy_action(restore).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(_) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                if restore {
                                    "System proxy restored"
                                } else {
                                    "System proxy applied"
                                },
                                None,
                            );
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "System proxy action failed",
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Executes offline emergency system-proxy recovery directly from the local recovery journal
    /// (works even when `qioqiod` is stopped or unreachable).
    pub fn emergency_restore_proxy_offline(&self, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = crate::infra::service::emergency_restore_local_guarded(false);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(res) => {
                            let level = if res.external_change {
                                ToastLevel::Warning
                            } else if res.proxy_restored {
                                ToastLevel::Success
                            } else {
                                ToastLevel::Warning
                            };
                            this.store.push_toast(
                                level,
                                format!("Offline Proxy Recovery: {}", res.status),
                                Some(res.detail),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Offline Proxy Recovery failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Re-scans local host PATH / Homebrew / nvm for all 5 ACP coding agent binaries.
    pub fn refresh_local_acp_backends(&mut self, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(probe_local_acp_backends());
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(statuses) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.local_acp_backends = statuses;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Starts (or connects to) a local unified `qioqiod` daemon, discovers its Gateway endpoint
    /// and hosted Harness sessions, and refreshes Desktop live state.
    pub fn start_or_connect_qioqiod(&self, cx: &mut Context<Self>) {
        self.start_or_connect_qioqiod_inner(false, cx);
    }

    /// Quiet startup variant: auto-detects or launches `qioqiod` on desktop boot without noisy
    /// warning toasts if `qioqiod` is unavailable (falls back cleanly to `--resume` local harness).
    pub fn start_or_connect_qioqiod_silent(&self, cx: &mut Context<Self>) {
        self.start_or_connect_qioqiod_inner(true, cx);
    }

    fn start_or_connect_qioqiod_inner(&self, silent: bool, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = crate::infra::service::start_local_qioqiod_blocking();
            let discovered = crate::infra::service::discover_local_gateway_endpoint();
            let _ = tx.send((res, discovered));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((res, discovered)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if let Some(ep) = discovered {
                        this.store.http_client.configure_gateway(Some(ep));
                        this.refresh_gateway_providers(cx);
                        this.refresh_gateway_control(cx);
                        this.refresh_gateway_integrations(cx);
                    }
                    this.store.refresh_discovered_sessions();
                    if !silent {
                        this.store.push_toast(
                            if res.ok {
                                ToastLevel::Success
                            } else {
                                ToastLevel::Warning
                            },
                            if res.ok {
                                "Local qioqiod connected"
                            } else {
                                "Could not start qioqiod"
                            },
                            Some(res.detail),
                        );
                    } else if res.ok {
                        tracing::info!(detail = %res.detail, "auto-connected local qioqiod");
                    } else {
                        tracing::warn!(detail = %res.detail, "auto-start qioqiod skipped; using local --resume harness fallback");
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Initializes the local Gateway Root CA certificate via `qioqio-cli ca init`.
    pub fn init_local_ca(&self, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(crate::infra::service::init_local_ca_blocking());
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.push_toast(
                        if res.ok {
                            ToastLevel::Success
                        } else {
                            ToastLevel::Warning
                        },
                        if res.ok {
                            "Local Root CA Initialized"
                        } else {
                            "Root CA Initialization Failed"
                        },
                        Some(res.detail),
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Restarts the managed background `qioqiod` service (macOS launchd / Linux systemd --user).
    pub fn restart_local_daemon(&self, cx: &mut Context<Self>) {
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = crate::infra::service::restart_daemon_blocking();
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.push_toast(
                        if res.ok {
                            ToastLevel::Success
                        } else {
                            ToastLevel::Warning
                        },
                        if res.ok {
                            "Background service restarted"
                        } else {
                            "Service restart unavailable"
                        },
                        Some(res.detail),
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Toggles a Gateway routing rule's `enabled` state and refreshes the rule list.
    pub fn toggle_gateway_rule(
        &self,
        rule_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let rid = rule_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.set_rule_enabled(&rid, enabled).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!(
                                    "Rule '{rule_id}' {}",
                                    if enabled { "enabled" } else { "disabled" }
                                ),
                                None,
                            );
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Toggle rule '{rule_id}' failed"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Deletes a Gateway routing rule (`DELETE /api/rules/{id}`) and refreshes control state.
    pub fn delete_gateway_rule(&self, rule_id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let rid = rule_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_rule(&rid).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Deleted rule '{rule_id}'"),
                                None,
                            );
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Delete rule '{rule_id}' failed"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Toggles an LLM endpoint (`PATCH /api/endpoints/{id}`) and refreshes Integrations state.
    pub fn toggle_gateway_endpoint(
        &self,
        endpoint_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let eid = endpoint_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.set_endpoint_enabled(&eid, enabled).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!(
                                    "Endpoint '{endpoint_id}' {}",
                                    if enabled { "enabled" } else { "disabled" }
                                ),
                                None,
                            );
                            this.refresh_gateway_integrations(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Update endpoint '{endpoint_id}' failed"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Deletes a custom LLM endpoint (`DELETE /api/endpoints/{id}`) and refreshes Integrations.
    pub fn delete_gateway_endpoint(&self, endpoint_id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let eid = endpoint_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_endpoint(&eid).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Deleted endpoint '{endpoint_id}'"),
                                None,
                            );
                            this.refresh_gateway_integrations(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Delete endpoint '{endpoint_id}' failed"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Deletes a custom bypass rule (`DELETE /api/bypass/{id}`) and refreshes Integrations.
    pub fn delete_gateway_bypass_rule(&self, bypass_id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let bid = bypass_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_bypass_rule(&bid).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Removed bypass rule '{bypass_id}'"),
                                None,
                            );
                            this.refresh_gateway_integrations(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Remove bypass '{bypass_id}' failed"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Submits a user decision (`allow_once` / `deny_once`) on a pending Gateway capability approval.
    pub fn decide_gateway_approval(
        &self,
        approval_id: String,
        decision: &'static str,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let aid = approval_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client
                .decide_capability_approval(&aid, decision, Some("decided in qioqio-desktop"))
                .await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Gateway approval '{approval_id}' -> {decision}"),
                                None,
                            );
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Gateway approval decision failed",
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Creates a provider on live `qioqiod` Gateway Control API and refreshes the provider list.
    pub fn create_gateway_provider(
        &mut self,
        req: CreateGatewayProviderRequest,
        cx: &mut Context<Self>,
    ) {
        self.create_gateway_provider_with_key(req, None, false, cx);
    }

    /// One-step provider creation:
    /// 1. Auto-discovers or launches local `qioqiod` if disconnected.
    /// 2. Creates the provider via `POST /api/providers`.
    /// 3. If `api_key` is provided, immediately stores it in OS Keychain via `PUT /api/providers/{id}/key`.
    /// 4. Automatically runs a connectivity test when a key (or local provider) is present.
    /// 5. Only closes the Add Provider form on success; preserves form inputs and displays inline error on failure.
    pub fn create_gateway_provider_with_key(
        &mut self,
        req: CreateGatewayProviderRequest,
        api_key: Option<String>,
        from_add_form: bool,
        cx: &mut Context<Self>,
    ) {
        if from_add_form {
            self.store.add_provider_submitting = true;
            self.store.add_provider_error = None;
            cx.notify();
        }
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let provider_id = req.id.clone();
        let provider_id_ui = req.id.clone();
        let is_local = req.local;
        let clean_key = api_key
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            if client.gateway_config().is_none() {
                let discovered = tokio::task::spawn_blocking(|| {
                    crate::infra::service::discover_local_gateway_endpoint().or_else(|| {
                        let res = crate::infra::service::start_local_qioqiod_blocking();
                        if res.ok {
                            crate::infra::service::discover_local_gateway_endpoint()
                        } else {
                            None
                        }
                    })
                })
                .await
                .ok()
                .flatten();
                if let Some(ep) = discovered {
                    client.configure_gateway(Some(ep));
                }
            }

            let create_res = client.create_provider(&req).await;
            let created_or_exists = match create_res {
                Ok(_) => Ok(()),
                Err(err) => {
                    let msg = err.to_string();
                    // If importing a key for an already-registered provider, proceed to save key cleanly.
                    if clean_key.is_some()
                        && (msg.to_ascii_lowercase().contains("already exists")
                            || msg.contains("409"))
                    {
                        Ok(())
                    } else {
                        Err(msg)
                    }
                }
            };
            if let Err(err_msg) = created_or_exists {
                let _ = tx.send(Err(err_msg));
                return;
            }

            let mut key_saved = false;
            if let Some(ref key) = clean_key {
                if let Err(err) = client.put_provider_key(&provider_id, key).await {
                    let _ = tx.send(Err(format!(
                        "Provider created, but saving API key to OS Keychain failed: {err}"
                    )));
                    return;
                }
                key_saved = true;
            }

            let test_res = if key_saved || is_local {
                client.test_provider(&provider_id, None).await.ok()
            } else {
                None
            };
            let _ = tx.send(Ok((key_saved, test_res)));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if from_add_form {
                        this.store.add_provider_submitting = false;
                    }
                    if this.store.importing_credential_id.as_deref()
                        == Some(provider_id_ui.as_str())
                    {
                        this.store.importing_credential_id = None;
                    }
                    match result {
                        Ok((key_saved, test_res)) => {
                            if from_add_form {
                                this.store.add_provider_open = false;
                                this.store.editing_provider_id = None;
                                this.store.provider_modal_test_result = None;
                                this.store.add_provider_error = None;
                            }
                            this.store.selected_provider_id = Some(provider_id_ui.clone());
                            if let Some(tr) = test_res {
                                this.store
                                    .provider_test_results
                                    .insert(provider_id_ui.clone(), tr);
                            }
                            this.store.push_toast(
                                ToastLevel::Success,
                                if key_saved {
                                    format!("Added '{provider_id_ui}' & saved key to OS Keychain")
                                } else {
                                    format!("Added provider '{provider_id_ui}'")
                                },
                                None,
                            );
                            this.refresh_gateway_providers(cx);
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            if from_add_form {
                                this.store.add_provider_error = Some(err.clone());
                            }
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Create provider '{provider_id_ui}' failed"),
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Updates an existing gateway provider's metadata and optionally replaces its OS Keychain API key.
    pub fn update_gateway_provider_and_key(
        &mut self,
        provider_id: String,
        req: UpdateGatewayProviderRequest,
        api_key: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.store.add_provider_submitting = true;
        self.store.add_provider_error = None;
        cx.notify();

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid_bg = provider_id.clone();
        let pid_ui = provider_id;
        let clean_key = api_key
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            if let Err(err) = client.update_provider_metadata(&pid_bg, &req).await {
                let _ = tx.send(Err(err.to_string()));
                return;
            }
            if let Some(ref key) = clean_key
                && let Err(err) = client.put_provider_key(&pid_bg, key).await
            {
                let _ = tx.send(Err(format!("Metadata saved, but Keychain update failed: {err}")));
                return;
            }
            let test_res = client.test_provider(&pid_bg, None).await.ok();
            let _ = tx.send(Ok(test_res));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.add_provider_submitting = false;
                    match result {
                        Ok(test_res) => {
                            this.store.add_provider_open = false;
                            this.store.editing_provider_id = None;
                            this.store.provider_modal_test_result = None;
                            this.store.add_provider_error = None;
                            this.store.selected_provider_id = Some(pid_ui.clone());
                            if let Some(tr) = test_res {
                                this.store.provider_test_results.insert(pid_ui.clone(), tr);
                            }
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Updated provider '{pid_ui}'"),
                                None,
                            );
                            this.refresh_gateway_providers(cx);
                            this.refresh_gateway_control(cx);
                        }
                        Err(err) => {
                            this.store.add_provider_error = Some(err.clone());
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Update provider '{pid_ui}' failed"),
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Probes a provider or local OpenAI-compatible server directly from inside the Provider modal.
    pub fn probe_provider_modal_connection(
        &mut self,
        editing_id: Option<String>,
        base_url: String,
        cx: &mut Context<Self>,
    ) {
        self.store.provider_modal_testing = true;
        self.store.provider_modal_test_result = None;
        cx.notify();

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res: Result<String, String> = if let Some(pid) = editing_id {
                match client.test_provider(&pid, None).await {
                    Ok(tr) => {
                        let lat = tr
                            .latency_ms
                            .map(|ms| format!(" ({:.0} ms)", ms))
                            .unwrap_or_default();
                        let models = tr
                            .discovered_models
                            .as_ref()
                            .map_or(0, std::vec::Vec::len);
                        if tr.ok {
                            Ok(format!("Connected{lat} · {models} model(s)"))
                        } else {
                            Err(tr.error.unwrap_or_else(|| "Connection probe failed".to_owned()))
                        }
                    }
                    Err(e) => Err(e.to_string()),
                }
            } else {
                match AgentHttpClient::probe_local_models_url(&base_url).await {
                    Ok(models) => Ok(format!("Reachable · {} model(s) detected", models.len())),
                    Err(e) => Err(e.to_string()),
                }
            };
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.provider_modal_testing = false;
                    this.store.provider_modal_test_result = Some(res);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Scans compliant local credential sources (official env vars, `~/.qioqio/credentials.toml`
    /// explicit API keys, and local Ollama / LM Studio servers) on a background thread.
    pub fn scan_local_credentials(&mut self, cx: &mut Context<Self>) {
        if self.store.scanning_local_credentials {
            return;
        }
        self.store.scanning_local_credentials = true;
        cx.notify();
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let found = scan_local_compliant_credentials();
            let _ = tx.send(found);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(found) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.scanning_local_credentials = false;
                    this.store.detected_local_credentials = found;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// One-click imports a locally detected credential (API key, Local server, or OAuth subscription)
    /// into `qioqiod` OS Keychain / SubscriptionStore.
    pub fn import_detected_credential(
        &mut self,
        cred: DetectedLocalCredential,
        cx: &mut Context<Self>,
    ) {
        self.store.importing_credential_id = Some(cred.provider_id.clone());
        if cred.kind == DetectedCredentialKind::OAuthSubscription {
            let Some(access_token) = cred
                .api_key
                .clone()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            else {
                self.store.importing_credential_id = None;
                self.store.push_toast(
                    ToastLevel::Error,
                    format!("Cannot import '{}'", cred.display_name),
                    Some("No OAuth access token found in credential file.".to_owned()),
                );
                cx.notify();
                return;
            };
            cx.notify();
            let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
            let sub_id = cred.provider_id.clone();
            let display_name = cred.display_name.clone();
            let adapter_id = cred
                .adapter_id
                .clone()
                .unwrap_or_else(|| "openai_chatgpt".to_owned());
            let provider_family = if adapter_id == "claude_oauth" {
                "anthropic"
            } else {
                "openai"
            };
            let refresh_token = cred.refresh_token.clone();
            let identity = cred.account_identity.clone();
            let plan_type = cred.plan_type.clone();
            let models = cred.models.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            rt.spawn(async move {
                if client.gateway_config().is_none() {
                    let discovered = tokio::task::spawn_blocking(|| {
                        crate::infra::service::discover_local_gateway_endpoint().or_else(|| {
                            let res = crate::infra::service::start_local_qioqiod_blocking();
                            if res.ok {
                                crate::infra::service::discover_local_gateway_endpoint()
                            } else {
                                None
                            }
                        })
                    })
                    .await
                    .ok()
                    .flatten();
                    if let Some(ep) = discovered {
                        client.configure_gateway(Some(ep));
                    }
                }

                let create_payload = serde_json::json!({
                    "id": sub_id,
                    "providerId": provider_family,
                    "adapterId": adapter_id,
                    "label": display_name,
                    "enabled": true,
                    "authMethod": "oauth_pkce",
                    "availableModels": models,
                });
                if let Err(err) = client.create_subscription(create_payload).await {
                    let msg = err.to_string();
                    if !(msg.to_ascii_lowercase().contains("already exists")
                        || msg.contains("409"))
                    {
                        let _ = tx.send(Err(msg));
                        return;
                    }
                }
                let complete_payload = serde_json::json!({
                    "directAccessToken": access_token,
                    "directRefreshToken": refresh_token,
                    "accountIdentity": identity,
                    "planType": plan_type,
                });
                let res = client
                    .import_subscription_tokens(&sub_id, complete_payload)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
            let weak = cx.entity().downgrade();
            let label_ui = cred.display_name;
            cx.spawn(async move |_, cx| {
                if let Ok(result) = rx.await {
                    let _ = weak.update(cx, |this, cx| {
                        this.store.importing_credential_id = None;
                        match result {
                            Ok(()) => {
                                this.store.push_toast(
                                    ToastLevel::Success,
                                    format!("Imported OAuth subscription '{label_ui}'"),
                                    Some("Ready on local /v1/chat/completions & /v1/messages proxy.".to_owned()),
                                );
                                this.refresh_gateway_providers(cx);
                            }
                            Err(err) => {
                                this.store.push_toast(
                                    ToastLevel::Error,
                                    format!("Import '{label_ui}' failed"),
                                    Some(err),
                                );
                            }
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
            return;
        }

        let req = CreateGatewayProviderRequest {
            id: cred.provider_id,
            name: cred.display_name,
            base_url: cred.base_url,
            protocol: cred.protocol,
            local: cred.local,
        };
        self.create_gateway_provider_with_key(req, cred.api_key, false, cx);
    }

    /// One-click imports all unimported locally detected credentials into `qioqiod` sequentially
    /// in one clean async batch so the UI gets a single summary toast without racing vault writes.
    pub fn import_all_detected_credentials(&mut self, cx: &mut Context<Self>) {
        let existing_ready: std::collections::HashSet<String> = self
            .store
            .live_providers
            .iter()
            .filter(|p| p.key_stored || p.is_local())
            .map(|p| p.id.clone())
            .chain(
                self.store
                    .live_subscriptions
                    .iter()
                    .filter(|s| s.token_stored && s.enabled)
                    .map(|s| s.id.clone()),
            )
            .collect();
        let pending: Vec<DetectedLocalCredential> = self
            .store
            .detected_local_credentials
            .iter()
            .filter(|c| !existing_ready.contains(&c.provider_id))
            .cloned()
            .collect();
        if pending.is_empty() {
            self.store.push_toast(
                ToastLevel::Info,
                "All detected credentials are already imported",
                None,
            );
            cx.notify();
            return;
        }
        let total = pending.len();
        self.store.importing_credential_id = Some("__all__".to_owned());
        cx.notify();

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            if client.gateway_config().is_none() {
                let discovered = tokio::task::spawn_blocking(|| {
                    crate::infra::service::discover_local_gateway_endpoint().or_else(|| {
                        let res = crate::infra::service::start_local_qioqiod_blocking();
                        if res.ok {
                            crate::infra::service::discover_local_gateway_endpoint()
                        } else {
                            None
                        }
                    })
                })
                .await
                .ok()
                .flatten();
                if let Some(ep) = discovered {
                    client.configure_gateway(Some(ep));
                }
            }

            let mut succeeded = 0usize;
            let mut failures: Vec<String> = Vec::new();
            for cred in pending {
                if cred.kind == DetectedCredentialKind::OAuthSubscription {
                    let Some(access_token) = cred
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        failures.push(format!("{}: missing access token", cred.display_name));
                        continue;
                    };
                    let adapter_id = cred
                        .adapter_id
                        .clone()
                        .unwrap_or_else(|| "openai_chatgpt".to_owned());
                    let provider_family = if adapter_id == "claude_oauth" {
                        "anthropic"
                    } else {
                        "openai"
                    };
                    let create_payload = serde_json::json!({
                        "id": cred.provider_id,
                        "providerId": provider_family,
                        "adapterId": adapter_id,
                        "label": cred.display_name,
                        "enabled": true,
                        "authMethod": "oauth_pkce",
                        "availableModels": cred.models,
                    });
                    if let Err(err) = client.create_subscription(create_payload).await {
                        let msg = err.to_string();
                        if !(msg.to_ascii_lowercase().contains("already exists")
                            || msg.contains("409"))
                        {
                            failures.push(format!("{}: {msg}", cred.display_name));
                            continue;
                        }
                    }
                    let import_payload = serde_json::json!({
                        "directAccessToken": access_token,
                        "directRefreshToken": cred.refresh_token,
                        "accountIdentity": cred.account_identity,
                        "planType": cred.plan_type,
                    });
                    match client
                        .import_subscription_tokens(&cred.provider_id, import_payload)
                        .await
                    {
                        Ok(_) => succeeded += 1,
                        Err(err) => failures.push(format!("{}: {err}", cred.display_name)),
                    }
                } else {
                    let req = CreateGatewayProviderRequest {
                        id: cred.provider_id.clone(),
                        name: cred.display_name.clone(),
                        base_url: cred.base_url.clone(),
                        protocol: cred.protocol.clone(),
                        local: cred.local,
                    };
                    if let Err(err) = client.create_provider(&req).await {
                        let msg = err.to_string();
                        if !(msg.to_ascii_lowercase().contains("already exists")
                            || msg.contains("409"))
                        {
                            failures.push(format!("{}: {msg}", cred.display_name));
                            continue;
                        }
                    }
                    if let Some(key) = cred
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && let Err(err) = client.put_provider_key(&cred.provider_id, key).await
                    {
                        failures.push(format!("{}: {err}", cred.display_name));
                        continue;
                    }
                    succeeded += 1;
                }
            }
            let _ = tx.send((succeeded, total, failures));
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((succeeded, total, failures)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.importing_credential_id = None;
                    if failures.is_empty() {
                        this.store.push_toast(
                            ToastLevel::Success,
                            format!("Imported {succeeded}/{total} local credentials"),
                            Some("Ready in OS Keychain and local /v1 proxy.".to_owned()),
                        );
                    } else if succeeded > 0 {
                        this.store.push_toast(
                            ToastLevel::Warning,
                            format!("Imported {succeeded}/{total} credentials ({} failed)", failures.len()),
                            Some(failures.into_iter().take(2).collect::<Vec<_>>().join("; ")),
                        );
                    } else {
                        this.store.push_toast(
                            ToastLevel::Error,
                            format!("Import All failed ({total} items)"),
                            Some(failures.into_iter().take(2).collect::<Vec<_>>().join("; ")),
                        );
                    }
                    this.refresh_gateway_providers(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Starts an interactive OAuth PKCE or Device Auth subscription login in `qioqiod`.
    pub fn start_oauth_login(
        &mut self,
        adapter_id: &str,
        label: &str,
        auth_method: &str,
        cx: &mut Context<Self>,
    ) {
        let adapter_id = adapter_id.to_owned();
        let label = label.to_owned();
        let auth_method = auth_method.to_owned();
        let account_id = format!(
            "oauth-{}-{}",
            adapter_id.replace('_', "-"),
            &Uuid::new_v4().simple().to_string()[..6]
        );
        let provider_id = if adapter_id == "claude_oauth" {
            "anthropic"
        } else {
            "openai"
        };
        self.store.add_provider_open = true;
        self.store.editing_provider_id = None;
        self.store.provider_modal_tab = ProviderModalTab::OAuth;
        self.store.pending_oauth_flow = Some(PendingOAuthFlow {
            account_id: account_id.clone(),
            adapter_id: adapter_id.clone(),
            label: label.clone(),
            auth_method: auth_method.clone(),
            authorize_url: None,
            verification_uri: None,
            user_code: None,
            state: String::new(),
            busy: true,
            error: None,
        });
        cx.notify();

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let acc_id_bg = account_id.clone();
        let adapter_bg = adapter_id.clone();
        let label_bg = label.clone();
        let method_bg = auth_method.clone();
        rt.spawn(async move {
            if client.gateway_config().is_none() {
                let discovered = tokio::task::spawn_blocking(|| {
                    crate::infra::service::discover_local_gateway_endpoint().or_else(|| {
                        let res = crate::infra::service::start_local_qioqiod_blocking();
                        if res.ok {
                            crate::infra::service::discover_local_gateway_endpoint()
                        } else {
                            None
                        }
                    })
                })
                .await
                .ok()
                .flatten();
                if let Some(ep) = discovered {
                    client.configure_gateway(Some(ep));
                }
            }
            let create_payload = serde_json::json!({
                "id": acc_id_bg,
                "providerId": provider_id,
                "adapterId": adapter_bg,
                "label": label_bg,
                "enabled": true,
                "authMethod": method_bg,
            });
            if let Err(err) = client.create_subscription(create_payload).await {
                let _ = tx.send(Err(err.to_string()));
                return;
            }
            let res = client
                .start_subscription_auth(&acc_id_bg)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(started) => {
                            let url_to_open = started
                                .authorize_url
                                .clone()
                                .or_else(|| started.verification_uri.clone());
                            if let Some(ref url) = url_to_open {
                                open_url_in_browser_best_effort(url);
                            }
                            this.store.pending_oauth_flow = Some(PendingOAuthFlow {
                                account_id,
                                adapter_id,
                                label,
                                auth_method,
                                authorize_url: started.authorize_url,
                                verification_uri: started.verification_uri,
                                user_code: started.user_code,
                                state: started.state,
                                busy: false,
                                error: None,
                            });
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            if let Some(ref mut flow) = this.store.pending_oauth_flow {
                                flow.busy = false;
                                flow.error = Some(err.clone());
                            }
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Start OAuth login failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Completes an active OAuth PKCE (pasted callback URL or code) or polls Device Auth.
    pub fn complete_oauth_login(&mut self, raw_code_input: String, cx: &mut Context<Self>) {
        let Some(flow) = self.store.pending_oauth_flow.clone() else {
            return;
        };
        let is_device = flow.auth_method == "device_auth";
        let (code_opt, state_opt) = parse_oauth_callback_input(&raw_code_input, &flow.state);
        if !is_device && code_opt.is_none() {
            if let Some(ref mut f) = self.store.pending_oauth_flow {
                f.error = Some("Paste the authorization code or callback URL first.".to_owned());
            }
            cx.notify();
            return;
        }
        if let Some(ref mut f) = self.store.pending_oauth_flow {
            f.busy = true;
            f.error = None;
        }
        cx.notify();

        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let acc_id = flow.account_id.clone();
        let label_ui = flow.label.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let payload = if is_device {
                serde_json::json!({ "state": flow.state })
            } else {
                serde_json::json!({
                    "code": code_opt,
                    "state": state_opt,
                })
            };
            let res = client
                .complete_subscription_auth(&acc_id, payload)
                .await
                .map_err(|e| e.to_string());
            if let Ok(ref val) = res
                && val.get("status").and_then(|v| v.as_str()) == Some("completed")
            {
                let _ = client.discover_subscription_models(&acc_id).await;
            }
            let _ = tx.send(res);
        });

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(val) => {
                            let status = val
                                .get("status")
                                .and_then(|v| v.as_str())
                                .unwrap_or("completed");
                            if status == "pending" || status == "slow_down" {
                                if let Some(ref mut f) = this.store.pending_oauth_flow {
                                    f.busy = false;
                                    f.error = Some("Still waiting for browser confirmation… click Poll Status again after approving.".to_owned());
                                }
                            } else if status == "expired" || status == "denied" {
                                if let Some(ref mut f) = this.store.pending_oauth_flow {
                                    f.busy = false;
                                    f.error = Some(format!("OAuth flow {status}. Start again."));
                                }
                            } else {
                                this.store.pending_oauth_flow = None;
                                if this.store.provider_modal_tab == ProviderModalTab::OAuth {
                                    this.store.add_provider_open = false;
                                }
                                this.store.push_toast(
                                    ToastLevel::Success,
                                    format!("Connected '{label_ui}' OAuth account"),
                                    Some("Available on local /v1/chat/completions & /v1/messages proxy.".to_owned()),
                                );
                                this.refresh_gateway_providers(cx);
                            }
                        }
                        Err(err) => {
                            if let Some(ref mut f) = this.store.pending_oauth_flow {
                                f.busy = false;
                                f.error = Some(err.clone());
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn refresh_subscription_account(&self, id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let id_bg = id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = tx.send(client.refresh_subscription(&id_bg).await.map_err(|e| e.to_string()));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(acc) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Refreshed '{}'", acc.label),
                                None,
                            );
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => this.store.push_toast(
                            ToastLevel::Error,
                            format!("Refresh '{id}' failed"),
                            Some(err),
                        ),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn discover_subscription_models_action(&self, id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let id_bg = id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = tx.send(
                client
                    .discover_subscription_models(&id_bg)
                    .await
                    .map_err(|e| e.to_string()),
            );
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(acc) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!(
                                    "Discovered {} model(s) for '{}'",
                                    acc.available_models.len(),
                                    acc.label
                                ),
                                None,
                            );
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => this.store.push_toast(
                            ToastLevel::Error,
                            format!("Discover models for '{id}' failed"),
                            Some(err),
                        ),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn delete_subscription_account(&self, id: String, cx: &mut Context<Self>) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let id_bg = id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = tx.send(client.delete_subscription(&id_bg).await.map_err(|e| e.to_string()));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Removed subscription '{id}'"),
                                None,
                            );
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => this.store.push_toast(
                            ToastLevel::Error,
                            format!("Remove '{id}' failed"),
                            Some(err),
                        ),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Deletes a provider from live `qioqiod` Gateway Control API and refreshes the provider list.
    pub fn delete_gateway_provider(
        &self,
        provider_id: String,
        cx: &mut Context<Self>,
    ) {
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let pid = provider_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res = client.delete_provider(&pid, true).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Deleted provider '{provider_id}'"),
                                None,
                            );
                            this.refresh_gateway_providers(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Delete provider '{provider_id}' failed"),
                                Some(err.to_string()),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Attaches GPUI Desktop to a live `qioqio-daemon` / `qioqiod` Harness session and streams
    /// incoming frames into `DesktopStore::apply_harness_delta`.
    pub fn connect_harness_session(
        &self,
        target: qioqio_daemon::AttachTarget,
        auth_token: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (rt, thread_id) = (
            self.store.runtime.clone(),
            self.store
                .active_thread_id
                .clone()
                .unwrap_or_else(|| "live-thread".to_owned()),
        );
        let turn_id = format!("live-turn-{}", Uuid::new_v4());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let opts = qioqio_daemon::AttachOptions {
                auth_token,
                ..qioqio_daemon::AttachOptions::default()
            };
            let res = HarnessSessionBridge::connect(target, opts, thread_id, turn_id).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(connect_res) = rx.await else {
                return;
            };
            let mut delta_rx = match connect_res {
                Ok((bridge, delta_rx)) => {
                    let ok = weak.update(cx, |this, cx| {
                        this.store.active_harness_bridge = Some(bridge);
                        cx.notify();
                    });
                    if ok.is_err() {
                        return;
                    }
                    delta_rx
                }
                Err(err) => {
                    let _ = weak.update(cx, |this, cx| {
                        this.store.push_toast(
                            ToastLevel::Error,
                            "Harness Attach Failed",
                            Some(err.to_string()),
                        );
                        cx.notify();
                    });
                    return;
                }
            };
            while let Some(delta) = delta_rx.recv().await {
                let disconnected = matches!(delta, HarnessUiDelta::Disconnected { .. });
                let ok = weak.update(cx, |this, cx| {
                    this.store.apply_harness_delta(delta);
                    if disconnected {
                        this.store.active_harness_bridge = None;
                    }
                    cx.notify();
                });
                if ok.is_err() || disconnected {
                    break;
                }
            }
        })
        .detach();
    }

    /// Creates a real non-destructive Git checkpoint for the active project (falling back to
    /// an informational timeline marker only when no Git repository is attached).
    pub fn create_checkpoint_live(&mut self, cx: &mut Context<Self>) {
        let Some(workdir) = self.store.active_workdir() else {
            self.store.inject_checkpoint_and_diff();
            cx.notify();
            return;
        };
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(git_create_checkpoint(&workdir));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(cp) => {
                            let turn_index = this
                                .store
                                .timelines
                                .get(&tid)
                                .map(|v| {
                                    v.iter()
                                        .filter(|i| {
                                            matches!(i, TimelineItem::CheckpointMarker { .. })
                                        })
                                        .count()
                                        + 1
                                })
                                .unwrap_or(1);
                            let ref_label = cp.git_ref.clone();
                            this.store
                                .timelines
                                .entry(tid.clone())
                                .or_default()
                                .push(TimelineItem::CheckpointMarker {
                                    id: format!("cp-{}", Uuid::new_v4()),
                                    turn_index,
                                    git_ref: cp.git_ref,
                                    files_changed: cp.files_changed,
                                    added: cp.added,
                                    removed: cp.removed,
                                    summary: format!(
                                        "Git checkpoint ({} file(s) tracked)",
                                        cp.files_changed
                                    ),
                                });
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Checkpoint #{turn_index} saved ({ref_label})"),
                                Some(format!("{} file(s) tracked", cp.files_changed)),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Warning,
                                "Git Checkpoint Unavailable",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Restores tracked files in the active Git workdir back to `git_ref`, automatically saving
    /// a safety backup SHA first when uncommitted edits exist.
    pub fn restore_checkpoint_live(
        &mut self,
        turn_index: usize,
        git_ref: String,
        cx: &mut Context<Self>,
    ) {
        let Some(workdir) = self.store.active_workdir() else {
            self.store.push_toast(
                ToastLevel::Warning,
                "No local Git project attached",
                Some(format!("Cannot restore checkpoint #{turn_index} ({git_ref}) without a real workspace.")),
            );
            cx.notify();
            return;
        };
        let rt = self.store.runtime.clone();
        let gref = git_ref.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let _ = tx.send(git_restore_checkpoint(&workdir, &gref));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(res) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match res {
                        Ok(backup_sha) => {
                            this.store.diff_scope = DiffScope::Checkpoint(turn_index);
                            let detail = match backup_sha {
                                Some(b) => format!("Checked out {git_ref} (pre-restore backup: {b})"),
                                None => format!("Checked out {git_ref}"),
                            };
                            this.store.push_toast(
                                ToastLevel::Success,
                                format!("Restored checkpoint #{turn_index}"),
                                Some(detail),
                            );
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!("Checkpoint #{turn_index} Restore Failed"),
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Runs a live, honest environment self-check off the UI thread (Core Runtime, Credentials,
    /// ACP Agents, and Workspace CLI Tools) and updates `DesktopStore::env_check_report`.
    pub fn refresh_env_self_check(&mut self, cx: &mut Context<Self>) {
        self.store.env_check_running = true;
        cx.notify();
        let rt = self.store.runtime.clone();
        let gw_cfg = self.store.http_client.gateway_config();
        let gw_connected = gw_cfg.is_some();
        let gw_url = gw_cfg.map(|c| c.base_url);
        let gw_ready_providers = self
            .store
            .live_providers
            .iter()
            .filter(|p| p.enabled && (p.key_stored || p.is_local()))
            .count();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let report = run_env_self_check_blocking(gw_connected, gw_url, gw_ready_providers);
            let acp = probe_local_acp_backends();
            let _ = tx.send((report, acp));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((report, acp)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.env_check_running = false;
                    this.store.env_check_report = Some(report);
                    this.store.local_acp_backends = acp;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Executes one user-triggered repair/install action from the Environment Self-Check page.
    pub fn run_env_fix_action(
        &mut self,
        item_id: String,
        action: EnvFixAction,
        cx: &mut Context<Self>,
    ) {
        match action {
            EnvFixAction::StartDaemon => {
                self.start_or_connect_qioqiod(cx);
                let weak = cx.entity().downgrade();
                let rt = self.store.runtime.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                rt.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
                    let _ = tx.send(());
                });
                cx.spawn(async move |_, cx| {
                    if rx.await.is_ok() {
                        let _ = weak.update(cx, |this, cx| {
                            this.refresh_env_self_check(cx);
                        });
                    }
                })
                .detach();
            }
            EnvFixAction::OpenProviders => {
                self.store.primary_mode = PrimaryMode::Resources;
                self.store.resources_tab = ResourcesTab::Providers;
                cx.notify();
            }
            EnvFixAction::OpenAgentsTab => {
                self.store.primary_mode = PrimaryMode::Integrations;
                self.store.integrations_tab = IntegrationsTab::Agents;
                cx.notify();
            }
            EnvFixAction::InitLocalCa => {
                self.init_local_ca(cx);
                let weak = cx.entity().downgrade();
                let rt = self.store.runtime.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                rt.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                    let _ = tx.send(());
                });
                cx.spawn(async move |_, cx| {
                    if rx.await.is_ok() {
                        let _ = weak.update(cx, |this, cx| {
                            this.refresh_env_self_check(cx);
                        });
                    }
                })
                .detach();
            }
            EnvFixAction::CopyInstallCommand { command, .. } => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(command.clone()));
                self.store.push_toast(
                    ToastLevel::Info,
                    "Copied install command",
                    Some(command),
                );
                cx.notify();
            }
            EnvFixAction::MigrateLegacyCredentials => {
                self.store.env_fix_busy_id = Some(item_id);
                cx.notify();
                let rt = self.store.runtime.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                rt.spawn_blocking(move || {
                    let _ = tx.send(run_migrate_legacy_credentials_blocking());
                });
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    if let Ok(res) = rx.await {
                        let _ = weak.update(cx, |this, cx| {
                            this.store.env_fix_busy_id = None;
                            match res {
                                Ok(msg) => {
                                    this.store.push_toast(
                                        ToastLevel::Success,
                                        "Credentials Migrated",
                                        Some(msg),
                                    );
                                    this.refresh_gateway_providers(cx);
                                }
                                Err(err) => {
                                    this.store.push_toast(
                                        ToastLevel::Error,
                                        "Migration Failed",
                                        Some(err),
                                    );
                                }
                            }
                            this.refresh_env_self_check(cx);
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            EnvFixAction::InstallNpmPackage { package, binary } => {
                self.store.env_fix_busy_id = Some(item_id);
                self.store.push_toast(
                    ToastLevel::Info,
                    format!("Installing {package}…"),
                    Some("Running `npm install -g` in background".to_owned()),
                );
                cx.notify();
                let rt = self.store.runtime.clone();
                let pkg = package.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                rt.spawn_blocking(move || {
                    let _ = tx.send(run_npm_global_install_blocking(&pkg, &binary));
                });
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    if let Ok(res) = rx.await {
                        let _ = weak.update(cx, |this, cx| {
                            this.store.env_fix_busy_id = None;
                            match res {
                                Ok(msg) => {
                                    this.store.push_toast(
                                        ToastLevel::Success,
                                        format!("Installed {package}"),
                                        Some(msg),
                                    );
                                }
                                Err(err) => {
                                    this.store.push_toast(
                                        ToastLevel::Error,
                                        format!("Install {package} Failed"),
                                        Some(err),
                                    );
                                }
                            }
                            this.refresh_env_self_check(cx);
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
        }
    }

    /// Runs safe, non-destructive automatic fixes (starting `qioqiod` & migrating legacy credentials).
    pub fn run_safe_env_auto_fixes(&mut self, cx: &mut Context<Self>) {
        let Some(report) = self.store.env_check_report.clone() else {
            self.refresh_env_self_check(cx);
            return;
        };
        let mut ran_any = false;
        for item in report.items {
            match item.fix_action {
                Some(EnvFixAction::StartDaemon) => {
                    ran_any = true;
                    self.run_env_fix_action(item.id, EnvFixAction::StartDaemon, cx);
                }
                Some(EnvFixAction::MigrateLegacyCredentials) => {
                    ran_any = true;
                    self.run_env_fix_action(item.id, EnvFixAction::MigrateLegacyCredentials, cx);
                }
                _ => {}
            }
        }
        if !ran_any {
            self.refresh_env_self_check(cx);
        }
    }

    /// Gracefully detaches any live Harness session bridge and returns to mock mode.
    pub fn disconnect_harness_session(&mut self, cx: &mut Context<Self>) {
        if let Some(bridge) = self.store.active_harness_bridge.take() {
            let _ = bridge.detach();
            self.store
                .push_toast(ToastLevel::Info, "Detached from Harness session", None);
            cx.notify();
        }
    }
}

/// Extracts `(code, state)` from a pasted OAuth callback URL (`http://localhost:1455/auth/callback?code=...&state=...`),
/// Claude Code's `code#state` format, or a bare authorization code.
fn parse_oauth_callback_input(raw: &str, expected_state: &str) -> (Option<String>, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, Some(expected_state.to_owned()));
    }
    if trimmed.contains("code=") {
        let query = trimmed.split_once('?').map_or(trimmed, |(_, q)| q);
        let query = query.split_once('#').map_or(query, |(q, _)| q);
        let mut code = None;
        let mut state = None;
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == "code" && !v.trim().is_empty() {
                    code = Some(v.trim().to_owned());
                } else if k == "state" && !v.trim().is_empty() {
                    state = Some(v.trim().to_owned());
                }
            }
        }
        return (
            code,
            state.or_else(|| (!expected_state.is_empty()).then(|| expected_state.to_owned())),
        );
    }
    if let Some((c, s)) = trimmed.split_once('#') {
        let code = (!c.trim().is_empty()).then(|| c.trim().to_owned());
        let state = (!s.trim().is_empty())
            .then(|| s.trim().to_owned())
            .or_else(|| (!expected_state.is_empty()).then(|| expected_state.to_owned()));
        return (code, state);
    }
    (
        Some(trimmed.to_owned()),
        (!expected_state.is_empty()).then(|| expected_state.to_owned()),
    )
}

fn open_url_in_browser_best_effort(url: &str) {
    if cfg!(test) {
        return;
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store() -> DesktopStore {
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime"),
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg_path = dir.path().join("desktop.toml");
        let db_path = dir.path().join("desktop.db");
        DesktopStore::bootstrap(rt, cfg_path, db_path, true, TracingRingBuffer::new())
    }

    #[test]
    fn presets_injectors_approvals_and_slash_commands() {
        let mut store = test_store();
        assert!(!store.projects.is_empty());
        assert!(!store.threads.is_empty());

        store.apply_preset(PresetId::PendingHighRiskApproval);
        assert_eq!(
            store.active_thread().expect("thread").status,
            SessionStatus::PendingApproval
        );
        let appr_id = store
            .active_timeline()
            .iter()
            .find_map(|item| match item {
                TimelineItem::ApprovalCard { id, .. } => Some(id.clone()),
                _ => None,
            })
            .expect("approval card");
        store.resolve_approval(&appr_id, ApprovalDecision::Deny);
        assert_eq!(store.active_thread().expect("thread").status, SessionStatus::Idle);

        store.apply_preset(PresetId::PlanModeReview);
        assert_eq!(store.active_thread().expect("thread").work_mode, WorkMode::Plan);
        let plan_id = store
            .active_timeline()
            .iter()
            .find_map(|item| match item {
                TimelineItem::ProposedPlanCard { id, .. } => Some(id.clone()),
                _ => None,
            })
            .expect("plan card");
        store.resolve_plan(&plan_id, true);
        assert_eq!(store.active_thread().expect("thread").work_mode, WorkMode::Act);

        // Slash command handling
        assert!(store.submit_composer_text("/compact").is_none());
        assert_eq!(store.active_thread().expect("thread").context_percent(), 18);

        // Prompt submit triggers stream job and queues follow-ups while streaming
        let job = store.submit_composer_text("Refactor worktree merge queue");
        assert!(job.is_some());
        assert!(store.submit_composer_text("Also add benchmarks").is_none());
        assert_eq!(store.active_queued().len(), 1);

        // Dev panel injectors
        store.stop_active_stream();
        store.inject_ask_user();
        store.inject_checkpoint_and_diff();
        store.inject_terminal_burst();
        assert!(store.terminal_open);
        assert!(store.right_dock_open);
    }

    #[test]
    fn single_empty_new_thread_draft_is_reused() {
        let mut store = test_store();
        let initial_len = store.threads.len();

        // First New Thread creates one empty draft
        let first_draft = store.create_thread(None, None);
        assert_eq!(store.threads.len(), initial_len + 1);
        assert_eq!(store.active_thread_id.as_deref(), Some(first_draft.as_str()));
        assert_eq!(store.active_thread().expect("draft").title, "New thread");

        // Repeated New Thread calls reuse the same empty draft instead of duplicating
        let second_call = store.create_thread(None, None);
        assert_eq!(second_call, first_draft);
        assert_eq!(store.threads.len(), initial_len + 1);

        // Switching project via New Thread updates the single draft's project instead of creating another
        let other_proj = store
            .projects
            .last()
            .expect("second project")
            .id
            .clone();
        let third_call = store.create_thread(Some(other_proj.clone()), Some("New thread".into()));
        assert_eq!(third_call, first_draft);
        assert_eq!(store.threads.len(), initial_len + 1);
        assert_eq!(store.active_thread().expect("draft").project_id, other_proj);

        // Once the user submits a message in the draft, a new draft can be created
        assert!(store.submit_composer_text("Implement single draft guard").is_some());
        assert_eq!(
            store.active_thread().expect("active").title,
            "Implement single draft guard"
        );
        let next_draft = store.create_thread(None, None);
        assert_ne!(next_draft, first_draft);
        assert_eq!(store.threads.len(), initial_len + 2);
    }

    #[test]
    fn distill_active_thread_writes_valid_skill_md_and_refreshes_index() {
        let mut store = test_store();
        let ws = tempfile::tempdir().expect("ws");
        store.add_project_from_path(ws.path());
        assert!(
            store
                .submit_composer_text("Verify cargo clippy and test workspace")
                .is_some()
        );
        let skill_path = store
            .distill_active_thread_to_skill("My Release Check!")
            .expect("distill skill");
        assert!(skill_path.is_file());
        let raw = std::fs::read_to_string(&skill_path).expect("read SKILL.md");
        assert!(raw.contains("name: my-release-check"));
        assert!(raw.contains("Verify cargo clippy and test workspace"));
        assert!(
            store
                .local_skills
                .iter()
                .any(|sk| sk.name == "my-release-check")
        );
    }

    #[test]
    fn fork_and_revert_thread_timeline_work_cleanly() {
        let mut store = test_store();
        store.create_thread(None, Some("Fork Test".into()));
        assert_eq!(store.active_timeline().len(), 0);
        assert!(store.submit_composer_text("First prompt").is_some());
        store.stop_active_stream();
        assert!(store.submit_composer_text("Second prompt").is_some());
        store.stop_active_stream();
        assert_eq!(store.active_timeline().len(), 4);

        let items = store.active_timeline().to_vec();
        let first_turn_id = items
            .iter()
            .find_map(|i| match i {
                TimelineItem::AssistantTurn { id, .. } => Some(id.clone()),
                _ => None,
            })
            .expect("first turn");
        let second_user_id = items
            .iter()
            .rev()
            .find_map(|i| match i {
                TimelineItem::UserMessage { id, .. } => Some(id.clone()),
                _ => None,
            })
            .expect("second user msg");

        let orig_tid = store.active_thread_id.clone().unwrap();
        let forked_tid = store
            .fork_thread_at_item(&first_turn_id)
            .expect("forked thread");
        assert_ne!(forked_tid, orig_tid);
        assert_eq!(store.active_timeline().len(), 2);

        store.select_thread(&orig_tid);
        let restored = store
            .revert_thread_to_user_message(&second_user_id)
            .expect("reverted text");
        assert_eq!(restored.text, "Second prompt");
        assert_eq!(store.active_timeline().len(), 2);
    }

    #[test]
    fn agent_switch_requires_confirmation_and_compresses_session_handoff() {
        let mut store = test_store();
        let tid = store.create_thread(None, Some("Agent Lock Test".into()));
        assert!(!store.active_thread_has_messages());

        // Empty thread switches directly with zero modal
        assert!(store.request_agent_backend_switch(AgentBackend::AcpClaudeCode));
        assert_eq!(store.active_agent_backend, AgentBackend::AcpClaudeCode);
        assert!(store.pending_agent_switch.is_none());

        // Once a message is sent, the session is bound to Claude Code
        assert!(store.submit_composer_text("Audit the auth handler").is_some());
        store.stop_active_stream();
        assert!(store.active_thread_has_messages());

        // Requesting Codex must NOT mutate the current session; opens secondary confirmation
        assert!(!store.request_agent_backend_switch(AgentBackend::AcpCodex));
        assert_eq!(store.active_agent_backend, AgentBackend::AcpClaudeCode);
        let pending = store
            .pending_agent_switch
            .clone()
            .expect("pending agent switch confirmation");
        assert_eq!(pending.from_backend, AgentBackend::AcpClaudeCode);
        assert_eq!(pending.to_backend, AgentBackend::AcpCodex);
        assert_eq!(pending.source_thread_id, tid);
        assert!(pending.preview_summary.contains("Audit the auth handler"));
        assert!(pending.preview_summary.contains("Claude Code → Codex"));

        // Cancel preserves current agent & clears modal
        store.cancel_agent_backend_switch();
        assert!(store.pending_agent_switch.is_none());
        assert_eq!(store.active_agent_backend, AgentBackend::AcpClaudeCode);
    }

    #[test]
    fn resolve_native_provider_prefers_ready_gateway_and_infers_model_provider() {
        let mut store = test_store();
        // Explicit model with no gateway providers infers canonical provider
        assert_eq!(
            store.resolve_native_provider_and_model("deepseek-reasoner"),
            (
                Some("deepseek".to_owned()),
                Some("deepseek-reasoner".to_owned())
            )
        );
        // Ready Gateway provider overrides untouched placeholder default
        store.live_providers.push(GatewayProviderSummary {
            id: "zhipu-main".to_owned(),
            name: "Zhipu GLM".to_owned(),
            base_url: "https://open.bigmodel.cn/api/paas/v4".to_owned(),
            protocol: "openai-compat".to_owned(),
            enabled: true,
            local: Some(false),
            auth_type: None,
            key_stored: true,
            health: "ok".to_owned(),
            p50: Some(120.0),
            err_rate: None,
            last_error: None,
            discovered_models: Some(vec!["glm-5.3-flash".to_owned()]),
        });
        assert_eq!(
            store.resolve_native_provider_and_model("claude-sonnet-4-5"),
            (Some("zhipu-main".to_owned()), None)
        );
        assert_eq!(
            store.resolve_native_provider_and_model("glm-5.3-flash"),
            (
                Some("zhipu-main".to_owned()),
                Some("glm-5.3-flash".to_owned())
            )
        );

        let _ = store.create_thread(None, Some("Retry Check".into()));
        assert!(store.submit_composer_text("Explain this error").is_some());
        assert_eq!(
            store.last_user_prompt().as_deref(),
            Some("Explain this error")
        );
    }

    #[test]
    fn resolve_native_harness_route_proxies_via_qioqiod_for_keychain_providers_and_oauth() {
        let mut store = test_store();
        store.http_client.configure_gateway(Some(
            crate::infra::http_client::GatewayEndpointConfig {
                base_url: "http://127.0.0.1:18082".to_owned(),
                bearer_token: Some("ctrl-secret-token".to_owned()),
            },
        ));
        store.live_providers.push(GatewayProviderSummary {
            id: "claude-code-settings".to_owned(),
            name: "Claude Code (settings.json)".to_owned(),
            base_url: "https://open.bigmodel.cn/api/anthropic".to_owned(),
            protocol: "anthropic".to_owned(),
            enabled: true,
            local: Some(false),
            auth_type: None,
            key_stored: true,
            health: "ok".to_owned(),
            p50: Some(130.0),
            err_rate: None,
            last_error: None,
            discovered_models: Some(vec!["glm-5.3-flash".to_owned(), "glm-5.4".to_owned()]),
        });
        store.live_subscriptions.push(
            serde_json::from_value(serde_json::json!({
                "id": "codex-chatgpt-oauth",
                "providerId": "codex-oauth",
                "adapterId": "openai_chatgpt",
                "label": "Codex / ChatGPT OAuth",
                "enabled": true,
                "availability": "available",
                "accountIdentity": "dev@example.com",
                "planType": "plus",
                "authMethod": "oauth_pkce",
                "authStatus": "active",
                "availableModels": ["gpt-5.3-codex", "gpt-5.4"],
                "health": "ok",
                "tokenStored": true,
                "createdAt": 1700000000.0,
                "updatedAt": 1700000000.0
            }))
            .expect("valid SubscriptionAccount JSON"),
        );

        // 1. Anthropic-protocol Keychain provider (`claude-code-settings`) routes via /v1/messages
        let glm_route = store.resolve_native_harness_route("glm-5.3-flash");
        assert_eq!(glm_route.provider.as_deref(), Some("anthropic"));
        assert_eq!(glm_route.model_id.as_deref(), Some("glm-5.3-flash"));
        assert!(
            glm_route
                .extra_env
                .contains(&("ANTHROPIC_BASE_URL".to_owned(), "http://127.0.0.1:18082".to_owned()))
        );
        assert!(
            glm_route
                .extra_env
                .contains(&("ANTHROPIC_API_KEY".to_owned(), "ctrl-secret-token".to_owned()))
        );

        // 2. Default claude-sonnet-4-5 also routes via Anthropic-protocol qioqiod proxy (never raw provider id)
        let claude_route = store.resolve_native_harness_route("claude-sonnet-4-5");
        assert_eq!(claude_route.provider.as_deref(), Some("anthropic"));
        assert_eq!(claude_route.model_id.as_deref(), Some("claude-sonnet-4-5"));
        assert!(
            claude_route
                .extra_env
                .iter()
                .any(|(k, v)| k == "ANTHROPIC_BASE_URL" && v == "http://127.0.0.1:18082")
        );

        // 3. Codex OAuth subscription model routes via OpenAI-compat /v1/chat/completions
        let codex_route = store.resolve_native_harness_route("gpt-5.3-codex");
        assert_eq!(codex_route.provider.as_deref(), Some("openai"));
        assert_eq!(codex_route.model_id.as_deref(), Some("gpt-5.3-codex"));
        assert!(
            codex_route.extra_env.contains(&(
                "OPENAI_BASE_URL".to_owned(),
                "http://127.0.0.1:18082/v1".to_owned()
            ))
        );
        assert!(
            codex_route
                .extra_env
                .contains(&("OPENAI_API_KEY".to_owned(), "ctrl-secret-token".to_owned()))
        );

        // 4. Explicit direct API key override bypasses qioqiod proxy injection
        store.live_turn_env_overrides = vec![("OPENROUTER_API_KEY".to_owned(), "sk-or-test".to_owned())];
        let direct_route = store.resolve_native_harness_route("openrouter/free");
        assert_eq!(direct_route.provider.as_deref(), Some("openrouter"));
        assert_eq!(direct_route.model_id.as_deref(), Some("openrouter/free"));
        assert!(direct_route.extra_env.is_empty());
    }

    #[test]
    fn toast_dedup_increments_repeat_count_without_flooding() {
        let mut store = test_store();
        store.push_toast(ToastLevel::Warning, "Gateway offline", Some("port 18082".into()));
        store.push_toast(ToastLevel::Warning, "Gateway offline", Some("port 18082".into()));
        store.push_toast(ToastLevel::Warning, "Gateway offline", Some("port 18082".into()));
        assert_eq!(store.toasts.len(), 1);
        assert_eq!(store.toasts[0].repeat_count, 3);
    }

    #[test]
    fn reasoning_effort_support_respects_model_and_acp_capabilities() {
        assert!(supported_reasoning_efforts(AgentBackend::Native, "claude-sonnet-4-5", &[]).is_some());
        assert!(supported_reasoning_efforts(AgentBackend::Native, "gpt-5.4", &[]).is_some());
        assert_eq!(
            supported_reasoning_efforts(AgentBackend::Native, "glm-5.3", &[])
                .expect("glm-5.3")
                .levels,
            vec![ReasoningEffort::Low, ReasoningEffort::High]
        );
        assert!(supported_reasoning_efforts(AgentBackend::Native, "deepseek-chat", &[]).is_none());
        assert!(supported_reasoning_efforts(AgentBackend::Native, "openrouter/free", &[]).is_none());

        // ACP relies strictly on dynamic configOptions (`thought_level` / effort option)
        assert!(supported_reasoning_efforts(AgentBackend::AcpCodex, "gpt-5.3-codex", &[]).is_none());
        let opts = vec![AcpDynamicConfigOption {
            id: "thought_level".into(),
            name: "Thinking".into(),
            category: Some("thought_level".into()),
            current_value: Some("medium".into()),
            choices: vec![
                AcpConfigChoice {
                    value: "low".into(),
                    label: "Low".into(),
                    description: None,
                    group: None,
                },
                AcpConfigChoice {
                    value: "medium".into(),
                    label: "Medium".into(),
                    description: None,
                    group: None,
                },
            ],
        }];
        let acp_sup = supported_reasoning_efforts(AgentBackend::AcpCodex, "gpt-5.3-codex", &opts)
            .expect("acp thought_level");
        assert_eq!(acp_sup.levels, vec![ReasoningEffort::Low, ReasoningEffort::Medium]);
        assert_eq!(acp_sup.default, ReasoningEffort::Medium);
    }

    #[test]
    fn page_navigation_back_preserves_state_and_streaming_activity_does_not_reorder() {
        let mut store = test_store();
        let tid = store.create_thread(None, Some("Streaming check".into()));
        let before_ms = store
            .threads
            .iter()
            .find(|t| t.id == tid)
            .expect("thread")
            .last_activity_ms;

        store.model_picker_provider = Some("anthropic".into());
        store.model_picker_query = "sonnet".into();
        store.navigate_to_mode(PrimaryMode::Resources, -240.0, true);
        assert_eq!(store.primary_mode, PrimaryMode::Resources);
        assert_eq!(store.page_nav_stack.len(), 1);

        // Token/tool deltas must NOT rewrite `last_activity_ms`
        store.apply_live_turn_event(LiveTurnEvent::MarkdownChunk {
            thread_id: tid.clone(),
            turn_id: "missing".into(),
            chunk: "token".into(),
        });
        assert_eq!(
            store
                .threads
                .iter()
                .find(|t| t.id == tid)
                .expect("thread")
                .last_activity_ms,
            before_ms
        );

        let restored = store.navigate_page_back().expect("pop nav snapshot");
        assert_eq!(restored.primary_mode, PrimaryMode::Workspace);
        assert_eq!(store.primary_mode, PrimaryMode::Workspace);
        assert_eq!(store.model_picker_provider.as_deref(), Some("anthropic"));
        assert_eq!(store.model_picker_query, "sonnet");
        assert!(store.model_picker_open);
        assert_eq!(store.pending_restore_scroll_y, Some(-240.0));
    }
}
