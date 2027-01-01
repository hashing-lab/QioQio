use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::domain::{
    DiffViewMode, PresetId, ReasoningEffort, SidebarOrganizeMode, SidebarSortOrder,
    SummaryPanelMode, SummarySectionVisibility, ThemePreference, UiDensity, WorkMode,
};
use crate::i18n::LanguagePreference;
use crate::infra::http_client::GatewayEndpointConfig;
use crate::theme::{CodeThemePreference, UiTypographySettings};

pub const SIDEBAR_WIDTH_DEFAULT: f32 = 308.0;
pub const UI_FONT_SIZE_MIN: f32 = 14.0;
pub const UI_FONT_SIZE_MAX: f32 = 20.0;
pub const UI_FONT_SIZE_DEFAULT: f32 = 16.0;
pub const CODE_FONT_SIZE_MIN: f32 = 11.0;
pub const CODE_FONT_SIZE_MAX: f32 = 18.0;
pub const CODE_FONT_SIZE_DEFAULT: f32 = 13.5;
pub const UI_FONT_SIZE_PRESETS: &[(&str, f32)] = &[
    ("14", 14.0),
    ("16", 16.0),
    ("18", 18.0),
    ("20", 20.0),
];
pub const CODE_FONT_SIZE_PRESETS: &[(&str, f32)] = &[
    ("12", 12.0),
    ("13", 13.0),
    ("14", 14.0),
    ("15", 15.0),
    ("16", 16.0),
];
pub const CURRENT_DESKTOP_CONFIG_VERSION: u32 = 9;

/// Controls what happens when the user closes the main Desktop window.
/// Closing the UI window NEVER terminates `qioqiod`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowCloseBehavior {
    #[default]
    Quit,
    HideToBackground,
}

impl WindowCloseBehavior {
    pub fn label(self) -> &'static str {
        match self {
            Self::Quit => "Quit UI (keep qioqiod running)",
            Self::HideToBackground => "Hide window to background",
        }
    }
}

/// Saved remote daemon WebSocket (`ws://`/`wss://`) or native SSH (`ssh://`) target.
/// Security invariant: NEVER persists plaintext bearer tokens or SSH passwords into `desktop.toml`
/// (only an optional environment variable name such as `QIOQIO_REMOTE_TOKEN`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDaemonProfile {
    pub name: String,
    /// Endpoint URI (`ssh://[user@]host[:port]/path`, `ws://...`, or `wss://...`).
    /// Kept as `ws_url` for backward compatibility with existing `desktop.toml` files.
    pub ws_url: String,
    #[serde(default)]
    pub token_env_var: Option<String>,
    /// Optional remote binary override for `ssh://` targets (defaults to `qioqio-harness` / auto-deployed `qioqio-remote-server`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_binary: Option<String>,
}

impl RemoteDaemonProfile {
    #[must_use]
    pub fn is_ssh(&self) -> bool {
        self.ws_url.trim().starts_with("ssh://")
    }

    #[must_use]
    pub fn transport_badge(&self) -> &'static str {
        if self.is_ssh() { "SSH" } else { "WS" }
    }
}

/// Supported primary search provider slugs persisted in `WebResearchDesktopSettings`.
pub const WEB_RESEARCH_PROVIDER_OPTIONS: &[&str] = &[
    "auto",
    "deepseek",
    "tavily",
    "brave",
    "exa",
    "searxng",
    "custom_json",
    "browser_extension",
    "public_academic",
];

/// Supported Web AI site identifiers for browser-assisted research (Antigravity strictly excluded).
pub const ALLOWED_DESKTOP_WEB_AI_SITES: &[&str] = &[
    "deepseek",
    "perplexity",
    "kimi",
    "chatgpt",
    "claude",
    "gemini",
    "qwen",
    "doubao",
    "yuanbao",
    "grok",
];

/// Returns `true` for Antigravity identifiers that violate the anti-abuse redline.
#[must_use]
pub fn is_forbidden_web_ai_site(site: &str) -> bool {
    let norm = site.trim().to_ascii_lowercase();
    norm == "agy" || norm == "antigravity" || norm.contains("antigravity")
}

/// Sanitizes an arbitrary Web AI site allowlist: lowercases, deduplicates, filters to supported
/// compliant sites, and strictly drops any Antigravity entry.
#[must_use]
pub fn sanitize_allowed_web_ai_sites(sites: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in sites {
        let norm = raw.trim().to_ascii_lowercase();
        if norm.is_empty() || is_forbidden_web_ai_site(&norm) {
            continue;
        }
        if ALLOWED_DESKTOP_WEB_AI_SITES.contains(&norm.as_str()) && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn default_web_research_provider() -> String {
    "auto".to_owned()
}

fn default_true_flag() -> bool {
    true
}

fn default_allowed_web_ai_sites() -> Vec<String> {
    ALLOWED_DESKTOP_WEB_AI_SITES
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// Backward-compatible Desktop settings for dual-tier Deep Research channels.
/// Never stores plaintext API keys in `desktop.toml` (keys stay in Keychain/env).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebResearchDesktopSettings {
    #[serde(default = "default_web_research_provider")]
    pub primary_search_provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deepseek_search_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub searxng_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_search_url: Option<String>,
    #[serde(default = "default_true_flag")]
    pub browser_research_enabled: bool,
    #[serde(default = "default_true_flag")]
    pub browser_web_ai_enabled: bool,
    #[serde(default = "default_allowed_web_ai_sites")]
    pub allowed_web_ai_sites: Vec<String>,
    #[serde(default)]
    pub blocked_domains: Vec<String>,
}

impl Default for WebResearchDesktopSettings {
    fn default() -> Self {
        Self {
            primary_search_provider: default_web_research_provider(),
            deepseek_search_base_url: None,
            searxng_url: None,
            custom_search_url: None,
            browser_research_enabled: true,
            browser_web_ai_enabled: true,
            allowed_web_ai_sites: default_allowed_web_ai_sites(),
            blocked_domains: Vec::new(),
        }
    }
}

impl WebResearchDesktopSettings {
    /// Normalizes provider slug, trims optional URLs, and enforces the Antigravity exclusion redline.
    pub fn sanitize(&mut self) {
        let prov = self.primary_search_provider.trim().to_ascii_lowercase();
        self.primary_search_provider = if WEB_RESEARCH_PROVIDER_OPTIONS.contains(&prov.as_str()) {
            prov
        } else {
            default_web_research_provider()
        };
        let clean_opt = |opt: &mut Option<String>| {
            *opt = opt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        };
        clean_opt(&mut self.deepseek_search_base_url);
        clean_opt(&mut self.searxng_url);
        clean_opt(&mut self.custom_search_url);
        self.allowed_web_ai_sites = sanitize_allowed_web_ai_sites(&self.allowed_web_ai_sites);
        let mut clean_domains = Vec::new();
        for raw in &self.blocked_domains {
            let d = raw.trim().to_ascii_lowercase();
            if !d.is_empty() && !clean_domains.contains(&d) {
                clean_domains.push(d);
            }
        }
        self.blocked_domains = clean_domains;
    }
}

/// Per-scenario capability overrides persisted in `desktop.toml` and propagated to
/// hosted `qioqio-harness` sessions via `QIOQIO_SCENARIO_CAPABILITIES_JSON`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScenarioCapabilityOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_shell: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_workspace_write: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_external_reads: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_network: Option<bool>,
}

impl ScenarioCapabilityOverride {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.allow_shell.is_none()
            && self.allow_workspace_write.is_none()
            && self.allow_external_reads.is_none()
            && self.allow_network.is_none()
    }
}

/// Resolved effective capability booleans for a Desktop hosted scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectiveScenarioCapabilities {
    pub allow_shell: bool,
    pub allow_workspace_write: bool,
    pub allow_external_reads: bool,
    pub allow_network: bool,
}

/// Built-in Desktop hosted defaults for each canonical scenario (mirrors `hosted_state.rs`).
#[must_use]
pub fn default_scenario_capabilities(scenario_id: &str) -> EffectiveScenarioCapabilities {
    let norm = crate::domain::normalize_desktop_scenario_id(scenario_id);
    match norm.as_str() {
        "cyber" | "code-audit" => EffectiveScenarioCapabilities {
            allow_shell: true,
            allow_workspace_write: true,
            allow_external_reads: true,
            allow_network: true,
        },
        "general-collab-proposal" => EffectiveScenarioCapabilities {
            allow_shell: false,
            allow_workspace_write: false,
            allow_external_reads: false,
            allow_network: true,
        },
        _ => EffectiveScenarioCapabilities {
            allow_shell: true,
            allow_workspace_write: true,
            allow_external_reads: false,
            allow_network: true,
        },
    }
}

/// Individual capability toggle field on a scenario configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScenarioCapabilityKind {
    Shell,
    WorkspaceWrite,
    ExternalReads,
    Network,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    #[serde(default)]
    pub config_schema_version: u32,
    #[serde(default)]
    pub language: LanguagePreference,
    pub theme_mode: ThemePreference,
    #[serde(default)]
    pub code_theme: CodeThemePreference,
    pub accent_hex: String,
    pub density: UiDensity,
    #[serde(default)]
    pub sidebar_organize_mode: SidebarOrganizeMode,
    #[serde(default)]
    pub sidebar_sort_order: SidebarSortOrder,
    pub font_size_ui: f32,
    #[serde(default)]
    pub ui_typography: UiTypographySettings,
    pub font_size_code: f32,
    #[serde(default)]
    pub code_font_family: Option<String>,
    #[serde(default)]
    pub favorite_model_ids: Vec<String>,
    pub sidebar_width: f32,
    pub right_dock_width: f32,
    pub terminal_height: f32,
    pub diff_view_mode: DiffViewMode,
    #[serde(default)]
    pub default_agent_backend: crate::infra::service::AgentBackend,
    pub default_model_id: String,
    /// Per-backend last selected model IDs (`backend.config_key()` -> `model_id`) so switching
    /// between Native and external ACP agents remembers each backend's model cleanly.
    #[serde(default)]
    pub default_models_by_backend: BTreeMap<String, String>,
    pub default_reasoning_effort: ReasoningEffort,
    pub default_work_mode: WorkMode,
    pub worktree_prefix: String,
    /// Optional custom root directory where QioQio creates Git worktrees
    /// (defaults to `$QIOQIO_WORKTREES_DIR` or `$QIOQIO_HOME/worktrees`, i.e. `~/.qioqio/worktrees`).
    #[serde(default)]
    pub worktree_root_dir: Option<String>,
    pub auto_checkpoint: bool,
    pub schedule_failure_notices: bool,
    pub readme_notice_projects: Vec<String>,
    /// Show Codex-style automatic next-step ghost suggestions (`Tab` to accept) in empty Composer.
    pub auto_next_step_suggestion: bool,
    /// Enable M6 complexity-aware adaptive plugin routing (`QIOQIO_ADAPTIVE_PLUGINS=1`).
    #[serde(default)]
    pub adaptive_plugin_routing: bool,
    /// Global hot-pluggable Harness module overrides (`module_id -> enabled`).
    #[serde(default)]
    pub module_overrides: BTreeMap<String, bool>,
    /// Global per-module option overrides (`"<module_id>.<toml_key>" -> bool`).
    #[serde(default)]
    pub module_option_overrides: BTreeMap<String, bool>,
    /// Per-scenario capability overrides (`scenario_id -> ScenarioCapabilityOverride`).
    #[serde(default)]
    pub scenario_capabilities: BTreeMap<String, ScenarioCapabilityOverride>,
    pub mock_stream_delay_ms: u64,
    pub mock_network_latency_ms: u64,
    pub default_preset: PresetId,
    pub dev_panel_open_on_start: bool,
    pub show_developer_tools: bool,
    pub use_in_memory_db: bool,
    /// Window close behavior (`quit` vs `hide_to_background`); never stops `qioqiod`.
    pub close_behavior: WindowCloseBehavior,
    /// Automatically detect and start local `qioqiod` on desktop launch.
    pub auto_start_daemon: bool,
    /// Automatically resume interrupted tasks on desktop restart from their recovered session checkpoint.
    #[serde(default)]
    pub auto_resume_interrupted_tasks: bool,
    /// Optional live `qioqiod` Gateway Control API base URL (e.g. `http://127.0.0.1:18082`).
    pub gateway_base_url: Option<String>,
    /// Optional path to the `0600` Bearer token file for Gateway Control API (never stores raw secrets in TOML).
    pub gateway_token_path: Option<String>,
    /// Optional local IPC socket path or `ws://` URL for live Harness daemon attachment.
    pub harness_ipc_target: Option<String>,
    /// Optional path to the `qioqiod` hosted-session discovery snapshot (`qioqiod-sessions.json`).
    pub session_registry_path: Option<String>,
    /// Saved remote `qioqio-daemon --ws` / SSH-tunneled targets (never stores plaintext tokens).
    #[serde(default)]
    pub remote_daemons: Vec<RemoteDaemonProfile>,
    /// Display mode of the floating Thread Summary Panel (`expanded` | `pill` | `hidden`).
    #[serde(default)]
    pub summary_panel_mode: SummaryPanelMode,
    /// Per-section visibility toggles inside the Thread Summary Panel.
    #[serde(default)]
    pub summary_sections: SummarySectionVisibility,
    /// Web search API and browser-extension research assist settings.
    #[serde(default)]
    pub web_research: WebResearchDesktopSettings,
    /// Embedded right-dock Web Viewer settings (backend preference, custom browser, incognito, LRU cap).
    #[serde(default)]
    pub web_viewer: WebViewerDesktopSettings,
    /// Local / system speech-to-text voice input settings.
    #[serde(default)]
    pub speech: SpeechDesktopSettings,
    /// Opt-in Mobile/Browser Companion Hub & E2EE Relay settings (secrets live in `0600` files, never TOML).
    #[serde(default)]
    pub remote_hub: RemoteHubDesktopSettings,
}

fn default_web_viewer_max_live_pages() -> usize {
    crate::domain::DEFAULT_MAX_LIVE_WEB_PAGES
}

/// Persistent configuration for the embedded right-dock Web Viewer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebViewerDesktopSettings {
    pub backend: crate::domain::WebBackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_browser_path: Option<String>,
    pub default_incognito: bool,
    #[serde(default = "default_web_viewer_max_live_pages")]
    pub max_live_pages: usize,
}

impl Default for WebViewerDesktopSettings {
    fn default() -> Self {
        Self {
            backend: crate::domain::WebBackendKind::Auto,
            custom_browser_path: None,
            default_incognito: false,
            max_live_pages: default_web_viewer_max_live_pages(),
        }
    }
}

impl WebViewerDesktopSettings {
    pub fn sanitize(&mut self) {
        self.custom_browser_path = self
            .custom_browser_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.max_live_pages = self.max_live_pages.clamp(
            crate::domain::MIN_MAX_LIVE_WEB_PAGES,
            crate::domain::MAX_MAX_LIVE_WEB_PAGES,
        );
    }
}

/// Persistent configuration for composer voice-to-text input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeechDesktopSettings {
    pub backend: crate::domain::SpeechBackendKind,
    pub model: crate::domain::LocalSttModelId,
    pub language: crate::domain::SpeechLanguage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_model_dir: Option<String>,
}

impl Default for SpeechDesktopSettings {
    fn default() -> Self {
        Self {
            backend: crate::domain::SpeechBackendKind::Auto,
            model: crate::domain::LocalSttModelId::SenseVoiceSmall,
            language: crate::domain::SpeechLanguage::Auto,
            custom_model_dir: None,
        }
    }
}

impl SpeechDesktopSettings {
    pub fn sanitize(&mut self) {
        self.custom_model_dir = self
            .custom_model_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }

    #[must_use]
    pub fn models_root_dir(&self) -> PathBuf {
        if let Some(custom) = self
            .custom_model_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return expand_tilde_path(custom);
        }
        DesktopConfig::qioqio_home_dir().join("models").join("stt")
    }
}

/// Default hosted public remote service URL used when no custom server is configured.
pub const DEFAULT_PUBLIC_REMOTE_URL: &str = "https://qioqio-remote.hashing.cn";

/// Persistent non-secret configuration for Desktop Remote Access.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteHubDesktopSettings {
    /// Local loopback HTTP/WS bind port (default `8788`).
    pub bind_port: u16,
    /// Legacy LAN toggle (kept for backwards-compatible config deserialization).
    #[serde(default)]
    pub allow_lan: bool,
    /// Optional custom remote service URL (defaults to [`DEFAULT_PUBLIC_REMOTE_URL`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Stable public host room identifier (auto-generated once; never secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    /// Explicit local directories remote clients are allowed to browse (empty by default).
    #[serde(default)]
    pub allowed_browse_roots: Vec<String>,
}

impl RemoteHubDesktopSettings {
    /// Returns the configured custom server URL, or [`DEFAULT_PUBLIC_REMOTE_URL`] if unset.
    #[must_use]
    pub fn effective_relay_url(&self) -> String {
        self.relay_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_PUBLIC_REMOTE_URL)
            .to_owned()
    }
}

impl Default for RemoteHubDesktopSettings {
    fn default() -> Self {
        Self {
            bind_port: 8788,
            allow_lan: false,
            relay_url: None,
            host_id: None,
            allowed_browse_roots: Vec::new(),
        }
    }
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            config_schema_version: CURRENT_DESKTOP_CONFIG_VERSION,
            language: LanguagePreference::System,
            theme_mode: ThemePreference::QioQioCream,
            code_theme: CodeThemePreference::Auto,
            accent_hex: "#326DA0".to_string(),
            density: UiDensity::Comfortable,
            sidebar_organize_mode: SidebarOrganizeMode::default(),
            sidebar_sort_order: SidebarSortOrder::RecentlyUpdated,
            font_size_ui: UI_FONT_SIZE_DEFAULT,
            ui_typography: UiTypographySettings::default(),
            font_size_code: CODE_FONT_SIZE_DEFAULT,
            code_font_family: None,
            favorite_model_ids: Vec::new(),
            sidebar_width: SIDEBAR_WIDTH_DEFAULT,
            right_dock_width: 460.0,
            terminal_height: 220.0,
            diff_view_mode: DiffViewMode::Unified,
            default_agent_backend: crate::infra::service::AgentBackend::Native,
            default_model_id: "claude-sonnet-4-5".to_string(),
            default_models_by_backend: BTreeMap::new(),
            default_reasoning_effort: ReasoningEffort::High,
            default_work_mode: WorkMode::Act,
            worktree_prefix: "qioqio/".to_string(),
            worktree_root_dir: None,
            schedule_failure_notices: false,
            readme_notice_projects: Vec::new(),
            auto_checkpoint: true,
            auto_next_step_suggestion: true,
            adaptive_plugin_routing: false,
            module_overrides: BTreeMap::new(),
            module_option_overrides: BTreeMap::new(),
            scenario_capabilities: BTreeMap::new(),
            mock_stream_delay_ms: 45,
            mock_network_latency_ms: 120,
            default_preset: PresetId::IdleWorkspace,
            dev_panel_open_on_start: false,
            show_developer_tools: false,
            use_in_memory_db: false,
            close_behavior: WindowCloseBehavior::Quit,
            auto_start_daemon: true,
            auto_resume_interrupted_tasks: false,
            gateway_base_url: None,
            gateway_token_path: None,
            harness_ipc_target: None,
            session_registry_path: None,
            remote_daemons: Vec::new(),
            summary_panel_mode: SummaryPanelMode::Expanded,
            summary_sections: SummarySectionVisibility::default(),
            web_research: WebResearchDesktopSettings::default(),
            web_viewer: WebViewerDesktopSettings::default(),
            speech: SpeechDesktopSettings::default(),
            remote_hub: RemoteHubDesktopSettings::default(),
        }
    }
}

impl DesktopConfig {
    /// Returns the last remembered model ID for `backend`, if any.
    #[must_use]
    pub fn default_model_for_backend(
        &self,
        backend: crate::infra::service::AgentBackend,
    ) -> Option<&str> {
        if backend == crate::infra::service::AgentBackend::Native {
            let trimmed = self.default_model_id.trim();
            return (!trimmed.is_empty()).then_some(trimmed);
        }
        self.default_models_by_backend
            .get(backend.config_key())
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Remembers `model_id` as the preferred new-thread model for `backend`.
    pub fn set_default_model_for_backend(
        &mut self,
        backend: crate::infra::service::AgentBackend,
        model_id: &str,
    ) {
        let trimmed = model_id.trim();
        if trimmed.is_empty() {
            return;
        }
        if backend == crate::infra::service::AgentBackend::Native {
            self.default_model_id = trimmed.to_owned();
        } else {
            self.default_models_by_backend
                .insert(backend.config_key().to_owned(), trimmed.to_owned());
        }
    }

    /// Resolves effective capabilities for `scenario_id` after applying saved overrides.
    #[must_use]
    pub fn effective_scenario_capabilities(&self, scenario_id: &str) -> EffectiveScenarioCapabilities {
        let norm = crate::domain::normalize_desktop_scenario_id(scenario_id);
        let mut eff = default_scenario_capabilities(&norm);
        if let Some(ov) = self.scenario_capabilities.get(&norm) {
            if let Some(v) = ov.allow_shell {
                eff.allow_shell = v;
            }
            if let Some(v) = ov.allow_workspace_write {
                eff.allow_workspace_write = v;
            }
            if let Some(v) = ov.allow_external_reads {
                eff.allow_external_reads = v;
            }
            if let Some(v) = ov.allow_network {
                eff.allow_network = v;
            }
        }
        eff
    }

    #[must_use]
    pub fn has_scenario_capability_override(&self, scenario_id: &str) -> bool {
        let norm = crate::domain::normalize_desktop_scenario_id(scenario_id);
        self.scenario_capabilities
            .get(&norm)
            .is_some_and(|ov| !ov.is_empty())
    }

    pub fn set_scenario_capability(
        &mut self,
        scenario_id: &str,
        kind: ScenarioCapabilityKind,
        enabled: bool,
    ) {
        let norm = crate::domain::normalize_desktop_scenario_id(scenario_id);
        let defaults = default_scenario_capabilities(&norm);
        let entry = self.scenario_capabilities.entry(norm.clone()).or_default();
        match kind {
            ScenarioCapabilityKind::Shell => {
                entry.allow_shell = (enabled != defaults.allow_shell).then_some(enabled);
            }
            ScenarioCapabilityKind::WorkspaceWrite => {
                entry.allow_workspace_write =
                    (enabled != defaults.allow_workspace_write).then_some(enabled);
            }
            ScenarioCapabilityKind::ExternalReads => {
                entry.allow_external_reads =
                    (enabled != defaults.allow_external_reads).then_some(enabled);
            }
            ScenarioCapabilityKind::Network => {
                entry.allow_network = (enabled != defaults.allow_network).then_some(enabled);
            }
        }
        if entry.is_empty() {
            self.scenario_capabilities.remove(&norm);
        }
    }

    pub fn reset_scenario_capabilities(&mut self, scenario_id: &str) {
        let norm = crate::domain::normalize_desktop_scenario_id(scenario_id);
        self.scenario_capabilities.remove(&norm);
    }

    #[must_use]
    pub fn scenario_capabilities_env_json(&self) -> Option<String> {
        let active: BTreeMap<&String, &ScenarioCapabilityOverride> = self
            .scenario_capabilities
            .iter()
            .filter(|(_, ov)| !ov.is_empty())
            .collect();
        if active.is_empty() {
            return None;
        }
        serde_json::to_string(&active).ok()
    }

    /// Resolves the shared QioQio home directory (`$QIOQIO_HOME`, else `$HOME/.qioqio`).
    #[must_use]
    pub fn qioqio_home_dir() -> PathBuf {
        if let Ok(home) = std::env::var("QIOQIO_HOME")
            && !home.trim().is_empty()
        {
            return expand_tilde_path(home.trim());
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home).join(".qioqio");
        }
        std::env::temp_dir().join("qioqio")
    }

    /// Persistent `0600` paired-devices digest store (`$QIOQIO_HOME/remote/devices.json`).
    #[must_use]
    pub fn remote_devices_path() -> PathBuf {
        Self::qioqio_home_dir().join("remote").join("devices.json")
    }

    /// Loads or creates the persistent `0600` host ownership secret for Relay v2
    /// (`$QIOQIO_HOME/remote/host-secret`, never serialized into `config.toml`).
    pub fn ensure_remote_host_secret() -> std::io::Result<String> {
        let dir = Self::qioqio_home_dir().join("remote");
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let path = dir.join("host-secret");
        if path.is_file()
            && let Ok(existing) = std::fs::read_to_string(&path)
        {
            let trimmed = existing.trim();
            if trimmed.len() >= 32 {
                return Ok(trimmed.to_owned());
            }
        }
        let secret = qioqio_daemon::E2eeChannel::random_hex_token()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        std::fs::write(&path, format!("{secret}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(secret)
    }

    /// Default canonical root directory for isolated Git worktrees:
    /// `$QIOQIO_WORKTREES_DIR` if set, otherwise `$QIOQIO_HOME/worktrees` (`~/.qioqio/worktrees`).
    #[must_use]
    pub fn default_worktree_root_dir() -> PathBuf {
        if let Ok(raw) = std::env::var("QIOQIO_WORKTREES_DIR")
            && !raw.trim().is_empty()
        {
            return expand_tilde_path(raw.trim());
        }
        Self::qioqio_home_dir().join("worktrees")
    }

    /// Effective root directory for isolated Git worktrees, honoring `desktop.toml`'s
    /// `worktree_root_dir` override (with `~` expansion) before falling back to the canonical default.
    #[must_use]
    pub fn resolve_worktree_root_dir(&self) -> PathBuf {
        if let Some(raw) = self
            .worktree_root_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return expand_tilde_path(raw);
        }
        Self::default_worktree_root_dir()
    }

    /// Root directory for per-session temporary workspaces when working without a project:
    /// `~/.qioqio/workspaces` (or `$QIOQIO_HOME/workspaces`).
    #[must_use]
    pub fn scratch_workspaces_root_dir() -> PathBuf {
        Self::qioqio_home_dir().join("workspaces")
    }

    /// Deterministic isolated per-session temporary workspace path under `$HOME`:
    /// `~/.qioqio/workspaces/<sanitized_thread_id>`.
    #[must_use]
    pub fn session_scratch_dir(thread_id: &str) -> PathBuf {
        let slug: String = thread_id
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let clean = slug.trim_matches('-');
        let leaf = if clean.is_empty() { "session" } else { clean };
        Self::scratch_workspaces_root_dir().join(leaf)
    }

    /// Ensures the isolated per-session temporary workspace exists on disk and returns its path.
    pub fn ensure_session_scratch_dir(thread_id: &str) -> std::io::Result<PathBuf> {
        let dir = Self::session_scratch_dir(thread_id);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// Default managed directory for newly created projects when the user does not attach an
    /// existing source folder: `~/.qioqio/projects` (or `$QIOQIO_HOME/projects`).
    #[must_use]
    pub fn managed_projects_root_dir() -> PathBuf {
        Self::qioqio_home_dir().join("projects")
    }

    pub fn desktop_home_dir() -> PathBuf {
        if let Ok(home) = std::env::var("QIOQIO_HOME")
            && !home.trim().is_empty()
        {
            return expand_tilde_path(home.trim()).join("desktop");
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home).join(".qioqio").join("desktop");
        }
        std::env::temp_dir().join("qioqio-desktop")
    }

    pub fn default_config_path() -> PathBuf {
        Self::desktop_home_dir().join("desktop.toml")
    }

    pub fn default_db_path() -> PathBuf {
        Self::desktop_home_dir().join("desktop.db")
    }

    /// Application-scoped persistent browser profile directory for the embedded Web Viewer
    /// (`$QIOQIO_HOME/desktop/web-profile`), isolated from system Chrome.
    #[must_use]
    pub fn web_profile_dir() -> PathBuf {
        Self::desktop_home_dir().join("web-profile")
    }

    #[must_use]
    pub fn web_profile_config(&self, incognito: bool) -> crate::domain::WebProfileConfig {
        crate::domain::WebProfileConfig {
            profile_dir: Self::web_profile_dir(),
            incognito,
            custom_browser_path: self
                .web_viewer
                .custom_browser_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(expand_tilde_path),
            preferred_backend: self.web_viewer.backend,
        }
    }

    /// Returns the configured UI font size clamped to the safe range (`12.0..=20.0`).
    #[must_use]
    pub fn clamped_ui_font_size(&self) -> f32 {
        if self.font_size_ui.is_finite() {
            self.font_size_ui.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX)
        } else {
            UI_FONT_SIZE_DEFAULT
        }
    }

    /// Scale multiplier relative to the `14.0px` design reference (`14->1.00`, `16->1.14`, `18->1.29`, `20->1.43`).
    #[must_use]
    pub fn ui_scale(&self) -> f32 {
        self.clamped_ui_font_size() / 14.0
    }

    /// Returns the configured code font size clamped to `11.0..=18.0` (default `13.5px`).
    #[must_use]
    pub fn clamped_code_font_size(&self) -> f32 {
        if self.font_size_code.is_finite() {
            self.font_size_code
                .clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX)
        } else {
            CODE_FONT_SIZE_DEFAULT
        }
    }

    /// Returns `true` only when `QIOQIO_DEV_MOCK=1|true|on|yes` is explicitly set,
    /// unlocking developer-only Mock Showcase injection controls inside Developer Panel.
    #[must_use]
    pub fn dev_mock_enabled() -> bool {
        std::env::var("QIOQIO_DEV_MOCK")
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "on" | "yes"
                )
            })
            .unwrap_or(false)
    }

    /// Resolves live Gateway Control API settings by reading the Bearer token from
    /// `gateway_token_path` on disk (if configured), keeping plaintext tokens out of TOML.
    pub fn resolve_gateway_endpoint(&self) -> Option<GatewayEndpointConfig> {
        let base_url = self
            .gateway_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_owned();
        let bearer_token = self
            .gateway_token_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|p| fs::read_to_string(p).ok())
            .map(|raw| raw.trim().to_owned())
            .filter(|t| !t.is_empty());
        Some(GatewayEndpointConfig {
            base_url,
            bearer_token,
        })
    }

    /// Resolves the `qioqiod` hosted-session registry file path, honoring `session_registry_path`
    /// when configured and falling back to the standard `$QIOQIO_HOME/run/qioqiod-sessions.json`.
    pub fn resolve_session_registry_path(&self) -> PathBuf {
        if let Some(raw) = self
            .session_registry_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return PathBuf::from(raw);
        }
        qioqio_daemon::default_session_registry_path(
            std::env::var("QIOQIO_HOME").ok().as_deref(),
            std::env::var("HOME").ok().as_deref(),
        )
    }

    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            let cfg = Self::default();
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = cfg.save(path);
            return Ok(cfg);
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed reading TOML config at {}", path.display()))?;
        let mut cfg = Self::from_toml_str(&raw)?;
        if cfg.config_schema_version < CURRENT_DESKTOP_CONFIG_VERSION {
            if cfg.config_schema_version < 4 {
                if (cfg.font_size_ui - 13.0).abs() < 0.01
                    || (cfg.font_size_ui - 14.0).abs() < 0.01
                    || (cfg.font_size_ui - 15.0).abs() < 0.01
                {
                    cfg.font_size_ui = UI_FONT_SIZE_DEFAULT;
                    cfg.font_size_code = 14.5;
                }
                if (cfg.sidebar_width - 280.0).abs() < 0.5 {
                    cfg.sidebar_width = 268.0;
                }
            }
            if cfg.config_schema_version < 5 {
                cfg.dev_panel_open_on_start = false;
            }
            if cfg.config_schema_version < 6 && cfg.worktree_prefix == "t3code/" {
                cfg.worktree_prefix = "qioqio/".to_string();
            }
            cfg.config_schema_version = CURRENT_DESKTOP_CONFIG_VERSION;
            let _ = cfg.save(path);
        }
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed creating config directory {}", parent.display())
            })?;
        }
        let encoded = self.to_toml_string()?;
        fs::write(path, encoded)
            .with_context(|| format!("failed writing TOML config to {}", path.display()))?;
        Ok(())
    }

    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).context("failed serializing DesktopConfig to TOML")
    }

    pub fn from_toml_str(raw: &str) -> Result<Self> {
        let mut cfg: Self = toml::from_str(raw).context("failed parsing DesktopConfig TOML")?;
        cfg.web_research.sanitize();
        cfg.web_viewer.sanitize();
        cfg.speech.sanitize();
        Ok(cfg)
    }
}

pub(crate) fn expand_tilde_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(rest);
    }
    if raw == "~"
        && let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home);
    }
    PathBuf::from(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_roundtrip_and_file_persistence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("desktop.toml");

        let cfg = DesktopConfig {
            theme_mode: ThemePreference::Light,
            mock_stream_delay_ms: 90,
            worktree_prefix: "dev/".to_string(),
            ..DesktopConfig::default()
        };

        cfg.save(&path).expect("save config");
        let loaded = DesktopConfig::load_or_default(&path).expect("load config");
        assert_eq!(loaded, cfg);

        let pretty = loaded.to_toml_string().expect("pretty toml");
        assert!(pretty.contains("theme_mode = \"light\""));
        assert!(pretty.contains("mock_stream_delay_ms = 90"));
    }

    #[test]
    fn remote_daemon_profiles_roundtrip_without_plaintext_secrets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("remote.toml");

        let mut cfg = DesktopConfig::default();
        cfg.remote_daemons.push(RemoteDaemonProfile {
            name: "build-box".to_string(),
            ws_url: "wss://build.internal:9090/ws".to_string(),
            token_env_var: Some("QIOQIO_REMOTE_TOKEN".to_string()),
            remote_binary: None,
        });
        cfg.remote_daemons.push(RemoteDaemonProfile {
            name: "gpu-ssh".to_string(),
            ws_url: "ssh://dev@gpu.internal:2222/workspace/app".to_string(),
            token_env_var: None,
            remote_binary: Some("qioqio-remote-server".to_string()),
        });
        cfg.save(&path).expect("save");
        let loaded = DesktopConfig::load_or_default(&path).expect("load");
        assert_eq!(loaded.remote_daemons.len(), 2);
        assert_eq!(loaded.remote_daemons[0].name, "build-box");
        assert_eq!(loaded.remote_daemons[0].transport_badge(), "WS");
        assert_eq!(
            loaded.remote_daemons[0].ws_url,
            "wss://build.internal:9090/ws"
        );
        assert!(loaded.remote_daemons[1].is_ssh());
        assert_eq!(loaded.remote_daemons[1].transport_badge(), "SSH");
        assert_eq!(
            loaded.remote_daemons[1].remote_binary.as_deref(),
            Some("qioqio-remote-server")
        );
        let raw = fs::read_to_string(&path).expect("read");
        assert!(!raw.contains("secret"));
        assert!(!raw.contains("bearer"));
    }

    #[test]
    fn ui_font_size_defaults_larger_and_clamps_bounds() {
        let mut cfg = DesktopConfig::default();
        assert_eq!(cfg.clamped_ui_font_size(), 16.0);
        assert!((cfg.ui_scale() - (16.0 / 14.0)).abs() < 0.001);

        cfg.font_size_ui = 8.0;
        assert_eq!(cfg.clamped_ui_font_size(), UI_FONT_SIZE_MIN);

        cfg.font_size_ui = 32.0;
        assert_eq!(cfg.clamped_ui_font_size(), UI_FONT_SIZE_MAX);

        // Legacy v0..v3 default configs migrate once to calibrated 16.0; explicit v4 14.0 is preserved.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("legacy.toml");
        fs::write(&path, "font_size_ui = 14.0\nfont_size_code = 13.0\n").unwrap();
        let migrated = DesktopConfig::load_or_default(&path).expect("migrate legacy");
        assert_eq!(migrated.config_schema_version, CURRENT_DESKTOP_CONFIG_VERSION);
        assert_eq!(migrated.font_size_ui, 16.0);

        let mut explicit_small = migrated;
        explicit_small.font_size_ui = 14.0;
        explicit_small.save(&path).expect("save explicit small");
        let reloaded = DesktopConfig::load_or_default(&path).expect("reload explicit small");
        assert_eq!(reloaded.font_size_ui, 14.0);
    }

    #[test]
    fn invalid_toml_returns_error() {
        let err = DesktopConfig::from_toml_str("theme_mode = [invalid").unwrap_err();
        assert!(err.to_string().contains("failed parsing DesktopConfig TOML"));
    }

    #[test]
    fn code_theme_font_and_favorites_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("code_prefs.toml");
        let cfg = DesktopConfig {
            code_theme: CodeThemePreference::TokyoNight,
            code_font_family: Some("JetBrains Mono".to_string()),
            font_size_code: 14.0,
            favorite_model_ids: vec!["claude-sonnet-4-5".to_string(), "gpt-5.4".to_string()],
            ..DesktopConfig::default()
        };
        cfg.save(&path).expect("save");
        let loaded = DesktopConfig::load_or_default(&path).expect("load");
        assert_eq!(loaded.code_theme, CodeThemePreference::TokyoNight);
        assert_eq!(loaded.code_font_family.as_deref(), Some("JetBrains Mono"));
        assert_eq!(loaded.clamped_code_font_size(), 14.0);
        assert_eq!(
            loaded.favorite_model_ids,
            vec!["claude-sonnet-4-5".to_string(), "gpt-5.4".to_string()]
        );
    }

    #[test]
    fn v4_config_migrates_dev_panel_open_on_start_to_false_while_preserving_font_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("v4.toml");
        fs::write(
            &path,
            "config_schema_version = 4\nfont_size_ui = 14.0\ndev_panel_open_on_start = true\n",
        )
        .expect("write v4");

        let migrated = DesktopConfig::load_or_default(&path).expect("migrate v4");
        assert_eq!(migrated.config_schema_version, CURRENT_DESKTOP_CONFIG_VERSION);
        assert!(!migrated.dev_panel_open_on_start);
        assert_eq!(migrated.font_size_ui, 14.0);

        let mut explicit_open = migrated;
        explicit_open.dev_panel_open_on_start = true;
        explicit_open.save(&path).expect("save v5");
        let reloaded = DesktopConfig::load_or_default(&path).expect("reload v5");
        assert!(reloaded.dev_panel_open_on_start);
    }

    #[test]
    fn ui_typography_roundtrip_and_legacy_config_compat() {
        use crate::theme::UiFontMode;

        // Legacy TOML missing `ui_typography` defaults to Custom + None + None
        let legacy = DesktopConfig::from_toml_str("theme_mode = \"light\"\n").expect("legacy");
        assert_eq!(legacy.ui_typography.mode, UiFontMode::Custom);
        assert_eq!(legacy.ui_typography.latin_font_family, None);
        assert_eq!(legacy.ui_typography.cjk_font_family, None);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ui_typo.toml");
        let mut cfg = DesktopConfig {
            ui_typography: UiTypographySettings {
                mode: UiFontMode::Custom,
                latin_font_family: Some("Inter".to_owned()),
                cjk_font_family: Some("Noto Sans CJK SC".to_owned()),
            },
            ..DesktopConfig::default()
        };
        cfg.save(&path).expect("save");
        let loaded = DesktopConfig::load_or_default(&path).expect("load");
        assert_eq!(loaded.ui_typography, cfg.ui_typography);

        // Switching away from Custom preserves saved latin/cjk custom selections
        cfg.ui_typography.mode = UiFontMode::Unified;
        cfg.save(&path).expect("save unified");
        let loaded_unified = DesktopConfig::load_or_default(&path).expect("load unified");
        assert_eq!(loaded_unified.ui_typography.mode, UiFontMode::Unified);
        assert_eq!(
            loaded_unified.ui_typography.latin_font_family.as_deref(),
            Some("Inter")
        );
        assert_eq!(
            loaded_unified.ui_typography.cjk_font_family.as_deref(),
            Some("Noto Sans CJK SC")
        );
    }

    #[test]
    fn v5_config_migrates_legacy_worktree_prefix_while_preserving_custom() {
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy_path = dir.path().join("v5_legacy.toml");
        fs::write(
            &legacy_path,
            "config_schema_version = 5\nworktree_prefix = \"t3code/\"\n",
        )
        .expect("write v5 legacy");

        let migrated = DesktopConfig::load_or_default(&legacy_path).expect("migrate v5 legacy");
        assert_eq!(migrated.config_schema_version, CURRENT_DESKTOP_CONFIG_VERSION);
        assert_eq!(migrated.worktree_prefix, "qioqio/");

        let custom_path = dir.path().join("v5_custom.toml");
        fs::write(
            &custom_path,
            "config_schema_version = 5\nworktree_prefix = \"dev/\"\n",
        )
        .expect("write v5 custom");

        let custom = DesktopConfig::load_or_default(&custom_path).expect("migrate v5 custom");
        assert_eq!(custom.config_schema_version, CURRENT_DESKTOP_CONFIG_VERSION);
        assert_eq!(custom.worktree_prefix, "dev/");
    }

    #[test]
    fn worktree_root_dir_roundtrip_and_resolution() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wt_root.toml");
        let custom_wt_root = dir.path().join("custom-worktrees");

        let cfg = DesktopConfig {
            worktree_root_dir: Some(custom_wt_root.to_string_lossy().into_owned()),
            ..DesktopConfig::default()
        };
        cfg.save(&path).expect("save config");
        let loaded = DesktopConfig::load_or_default(&path).expect("load config");
        assert_eq!(loaded.config_schema_version, CURRENT_DESKTOP_CONFIG_VERSION);
        assert_eq!(loaded.resolve_worktree_root_dir(), custom_wt_root);

        // Legacy v7 TOML without worktree_root_dir migrates cleanly to v8 with default None
        let v7_path = dir.path().join("v7.toml");
        fs::write(&v7_path, "config_schema_version = 7\n").expect("write v7");
        let migrated = DesktopConfig::load_or_default(&v7_path).expect("migrate v7");
        assert_eq!(migrated.config_schema_version, CURRENT_DESKTOP_CONFIG_VERSION);
        assert_eq!(migrated.worktree_root_dir, None);
        assert!(migrated.resolve_worktree_root_dir().ends_with("worktrees"));
    }

    #[test]
    fn web_research_settings_backward_compat_and_antigravity_exclusion() {
        // Legacy desktop.toml without [web_research] loads defaults cleanly.
        let legacy = DesktopConfig::from_toml_str("theme_mode = \"light\"\n").expect("legacy");
        assert_eq!(legacy.web_research.primary_search_provider, "auto");
        assert!(legacy.web_research.browser_research_enabled);
        assert!(legacy.web_research.browser_web_ai_enabled);
        assert!(
            !legacy
                .web_research
                .allowed_web_ai_sites
                .iter()
                .any(|s| is_forbidden_web_ai_site(s)),
            "default allowed_web_ai_sites must never include Antigravity"
        );

        // Adversarial/corrupt TOML attempting to add Antigravity is stripped on load.
        let hostile = r#"
[web_research]
primary_search_provider = "deepseek"
deepseek_search_base_url = "https://api.deepseek.com/v1"
searxng_url = "http://127.0.0.1:8888"
browser_research_enabled = true
browser_web_ai_enabled = true
allowed_web_ai_sites = ["perplexity", "antigravity", "agy", "deepseek", "ANTIGRAVITY-pro"]
blocked_domains = ["internal.corp", "  mail.example.com "]
"#;
        let parsed = DesktopConfig::from_toml_str(hostile).expect("parse web_research");
        assert_eq!(parsed.web_research.primary_search_provider, "deepseek");
        assert_eq!(
            parsed.web_research.deepseek_search_base_url.as_deref(),
            Some("https://api.deepseek.com/v1")
        );
        assert_eq!(
            parsed.web_research.searxng_url.as_deref(),
            Some("http://127.0.0.1:8888")
        );
        assert_eq!(
            parsed.web_research.allowed_web_ai_sites,
            vec!["perplexity".to_owned(), "deepseek".to_owned()]
        );
        assert_eq!(
            parsed.web_research.blocked_domains,
            vec!["internal.corp".to_owned(), "mail.example.com".to_owned()]
        );
    }

    #[test]
    fn remote_hub_allowed_browse_roots_defaults_empty_and_roundtrips() {
        let legacy = DesktopConfig::from_toml_str("theme_mode = \"light\"\n").expect("legacy");
        assert!(legacy.remote_hub.allowed_browse_roots.is_empty());

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("remote_hub_roots.toml");
        let mut cfg = DesktopConfig::default();
        cfg.remote_hub.allowed_browse_roots =
            vec!["/tmp/work".to_owned(), "/tmp/repos".to_owned()];
        cfg.save(&path).expect("save");
        let loaded = DesktopConfig::load_or_default(&path).expect("load");
        assert_eq!(
            loaded.remote_hub.allowed_browse_roots,
            vec!["/tmp/work".to_owned(), "/tmp/repos".to_owned()]
        );
    }

    #[test]
    fn web_viewer_settings_default_clamp_and_roundtrip() {
        let legacy = DesktopConfig::from_toml_str("theme_mode = \"light\"\n").expect("legacy");
        assert_eq!(legacy.web_viewer.backend, crate::domain::WebBackendKind::Auto);
        assert_eq!(legacy.web_viewer.custom_browser_path, None);
        assert!(!legacy.web_viewer.default_incognito);
        assert_eq!(
            legacy.web_viewer.max_live_pages,
            crate::domain::DEFAULT_MAX_LIVE_WEB_PAGES
        );

        let clamped = DesktopConfig::from_toml_str(
            "[web_viewer]\nbackend = \"cdp\"\ncustom_browser_path = \"  /opt/chrome  \"\ndefault_incognito = true\nmax_live_pages = 99\n",
        )
        .expect("parse web_viewer");
        assert_eq!(clamped.web_viewer.backend, crate::domain::WebBackendKind::Cdp);
        assert_eq!(
            clamped.web_viewer.custom_browser_path.as_deref(),
            Some("/opt/chrome")
        );
        assert!(clamped.web_viewer.default_incognito);
        assert_eq!(
            clamped.web_viewer.max_live_pages,
            crate::domain::MAX_MAX_LIVE_WEB_PAGES
        );

        let zero_clamped = DesktopConfig::from_toml_str("[web_viewer]\nmax_live_pages = 0\n")
            .expect("zero clamped");
        assert_eq!(
            zero_clamped.web_viewer.max_live_pages,
            crate::domain::MIN_MAX_LIVE_WEB_PAGES
        );
    }
}
