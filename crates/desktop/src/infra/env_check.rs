//! Honest environment self-check & one-click repair engine for QioQio Desktop.
//!
//! Never fabricates "Ready" status: probes real binaries (`qioqio-harness`, `qioqiod`,
//! authorized ACP adapters, `git`, `rg`, `sg`, `npm`), real credentials/providers, and
//! local Root CA state, exposing safe one-click repair or copyable install commands.

use std::path::PathBuf;
use std::process::Command;

use chrono::Utc;
use serde_json::Value;

use crate::i18n::{Locale, tr};
use crate::infra::config::DesktopConfig;
use crate::infra::service::{
    AgentBackend, find_qioqiod_bin, find_tool_binary, inspect_local_ca_status,
    probe_local_acp_backends, qioqio_home_dir,
};
use crate::state::live_turn::{enriched_gui_path, find_qioqio_harness_bin};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvCheckCategory {
    CoreRuntime,
    Credentials,
    AcpAgents,
    WorkspaceTools,
}

impl EnvCheckCategory {
    pub const ALL: [Self; 4] = [
        Self::CoreRuntime,
        Self::Credentials,
        Self::AcpAgents,
        Self::WorkspaceTools,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::CoreRuntime => tr(locale, "Core runtime", "核心运行时"),
            Self::Credentials => tr(locale, "Credentials", "凭据"),
            Self::AcpAgents => tr(locale, "ACP coding agents", "ACP 编程 Agent"),
            Self::WorkspaceTools => tr(locale, "Workspace tools", "工作区工具"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvCheckSeverity {
    Ready,
    Blocking,
    Warning,
    OptionalMissing,
}

impl EnvCheckSeverity {
    #[must_use]
    pub fn label(self) -> &'static str {
        self.label_for(Locale::EnUs)
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Ready => tr(locale, "Ready", "就绪"),
            Self::Blocking => tr(locale, "Blocking", "阻断"),
            Self::Warning => tr(locale, "Attention", "需关注"),
            Self::OptionalMissing => tr(locale, "Optional", "可选"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvFixAction {
    StartDaemon,
    OpenProviders,
    MigrateLegacyCredentials,
    InstallNpmPackage { package: String, binary: String },
    InitLocalCa,
    CopyInstallCommand { command: String, label: String },
    OpenAgentsTab,
}

impl EnvFixAction {
    #[must_use]
    pub fn button_label(&self) -> String {
        self.button_label_for(Locale::EnUs)
    }

    #[must_use]
    pub fn button_label_for(&self, locale: Locale) -> String {
        match self {
            Self::StartDaemon => tr(locale, "Start qioqiod", "启动 qioqiod").to_owned(),
            Self::OpenProviders => tr(locale, "Add API Key", "配置 API Key").to_owned(),
            Self::MigrateLegacyCredentials => {
                tr(locale, "Migrate to keychain", "迁移至密钥链").to_owned()
            }
            Self::InstallNpmPackage { .. } => tr(locale, "Install via npm", "通过 npm 安装").to_owned(),
            Self::InitLocalCa => tr(locale, "Init Root CA", "初始化根证书").to_owned(),
            Self::CopyInstallCommand { label, .. } => match label.as_str() {
                "Copy Build Cmd" => tr(locale, "Copy build command", "复制构建命令").to_owned(),
                "Copy Install Cmd" => tr(locale, "Copy install command", "复制安装命令").to_owned(),
                "Copy Check Cmd" => tr(locale, "Copy check command", "复制检查命令").to_owned(),
                _ => label.clone(),
            },
            Self::OpenAgentsTab => tr(locale, "Select Agent", "选择 Agent").to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvCheckItem {
    pub id: String,
    pub category: EnvCheckCategory,
    pub title: String,
    pub severity: EnvCheckSeverity,
    pub detail: String,
    pub fix_action: Option<EnvFixAction>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvCheckReport {
    pub checked_at: String,
    pub items: Vec<EnvCheckItem>,
}

impl EnvCheckReport {
    #[must_use]
    pub fn blocking_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.severity == EnvCheckSeverity::Blocking)
            .count()
    }

    #[must_use]
    pub fn warning_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.severity == EnvCheckSeverity::Warning)
            .count()
    }

    #[must_use]
    pub fn optional_missing_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.severity == EnvCheckSeverity::OptionalMissing)
            .count()
    }

    #[must_use]
    pub fn ready_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.severity == EnvCheckSeverity::Ready)
            .count()
    }

    #[must_use]
    pub fn has_safe_auto_fixes(&self) -> bool {
        self.items.iter().any(|i| {
            matches!(
                i.fix_action,
                Some(EnvFixAction::StartDaemon | EnvFixAction::MigrateLegacyCredentials)
            )
        })
    }
}

fn detect_env_api_keys() -> Vec<&'static str> {
    const VARS: &[(&str, &str)] = &[
        ("ANTHROPIC_API_KEY", "Anthropic"),
        ("ANTHROPIC_AUTH_TOKEN", "Anthropic"),
        ("OPENAI_API_KEY", "OpenAI"),
        ("DEEPSEEK_API_KEY", "DeepSeek"),
        ("GEMINI_API_KEY", "Gemini"),
        ("OPENROUTER_API_KEY", "OpenRouter"),
    ];
    let mut found = Vec::new();
    for &(var, name) in VARS {
        if std::env::var(var).is_ok_and(|v| !v.trim().is_empty()) && !found.contains(&name) {
            found.push(name);
        }
    }
    found
}

fn probe_harness_auth_status(harness_bin: &PathBuf) -> Option<Value> {
    let out = Command::new(harness_bin)
        .env("PATH", enriched_gui_path())
        .args(["auth", "status", "--json"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice::<Value>(&out.stdout).ok()
}

fn os_install_cmd(mac_cmd: &str, linux_cmd: &str) -> String {
    if cfg!(target_os = "macos") {
        mac_cmd.to_owned()
    } else {
        linux_cmd.to_owned()
    }
}

/// Runs a complete, honest live environment self-check off the UI thread.
#[must_use]
pub fn run_env_self_check_blocking(
    gateway_connected: bool,
    gateway_base_url: Option<String>,
    gateway_ready_providers: usize,
) -> EnvCheckReport {
    let mut items = Vec::new();

    // 1. Core Runtime: qioqio-harness + qioqiod
    let harness_bin = find_qioqio_harness_bin();
    match &harness_bin {
        Some(path) => items.push(EnvCheckItem {
            id: "core-harness".to_owned(),
            category: EnvCheckCategory::CoreRuntime,
            title: "qioqio-harness Engine".to_owned(),
            severity: EnvCheckSeverity::Ready,
            detail: format!("Found at {}", path.display()),
            fix_action: None,
        }),
        None => items.push(EnvCheckItem {
            id: "core-harness".to_owned(),
            category: EnvCheckCategory::CoreRuntime,
            title: "qioqio-harness Engine".to_owned(),
            severity: EnvCheckSeverity::Blocking,
            detail: "Not found inside QioQio.app/Contents/MacOS or on GUI PATH. Live chat turns cannot start.".to_owned(),
            fix_action: Some(EnvFixAction::CopyInstallCommand {
                command: "./gateway/packaging/build-release.sh".to_owned(),
                label: "Copy Build Cmd".to_owned(),
            }),
        }),
    }

    let qioqiod_bin = find_qioqiod_bin();
    if gateway_connected {
        let ep = gateway_base_url.unwrap_or_else(|| "127.0.0.1".to_owned());
        items.push(EnvCheckItem {
            id: "core-qioqiod".to_owned(),
            category: EnvCheckCategory::CoreRuntime,
            title: "qioqiod Unified Daemon".to_owned(),
            severity: EnvCheckSeverity::Ready,
            detail: format!("Connected · {ep}"),
            fix_action: None,
        });
    } else if let Some(path) = &qioqiod_bin {
        items.push(EnvCheckItem {
            id: "core-qioqiod".to_owned(),
            category: EnvCheckCategory::CoreRuntime,
            title: "qioqiod Unified Daemon".to_owned(),
            severity: EnvCheckSeverity::Warning,
            detail: format!(
                "Binary ready ({}) but daemon is not running. Start it for Gateway Keychain, usage metrics, and multi-session hosting.",
                path.display()
            ),
            fix_action: Some(EnvFixAction::StartDaemon),
        });
    } else {
        items.push(EnvCheckItem {
            id: "core-qioqiod".to_owned(),
            category: EnvCheckCategory::CoreRuntime,
            title: "qioqiod Unified Daemon".to_owned(),
            severity: EnvCheckSeverity::Warning,
            detail: "qioqiod binary not found (Desktop will use local --resume harness turns, without Gateway routing/Keychain).".to_owned(),
            fix_action: Some(EnvFixAction::CopyInstallCommand {
                command: "cargo build --release -p qioqiod -p qioqio-cli".to_owned(),
                label: "Copy Build Cmd".to_owned(),
            }),
        });
    }

    // 2. Credentials & Model Access
    let acp_statuses = probe_local_acp_backends();
    let ready_acp_names: Vec<&str> = acp_statuses
        .iter()
        .filter(|s| s.backend != AgentBackend::Native && s.installed)
        .map(|s| s.backend.short_label())
        .collect();
    let env_keys = detect_env_api_keys();
    let primary_creds_path = qioqio_home_dir().join("credentials.toml");
    let dot_creds_path = DesktopConfig::qioqio_home_dir().join("credentials.toml");
    let legacy_creds_path = if primary_creds_path.is_file() {
        primary_creds_path
    } else if dot_creds_path.is_file() {
        dot_creds_path
    } else {
        primary_creds_path
    };
    let legacy_creds_exists = legacy_creds_path.is_file();
    let auth_json = harness_bin.as_ref().and_then(probe_harness_auth_status);
    let harness_registered = auth_json
        .as_ref()
        .and_then(|v| v.get("registered_providers").and_then(Value::as_u64))
        .unwrap_or(0) as usize;
    let total_providers = gateway_ready_providers.max(harness_registered);

    if total_providers > 0 || !env_keys.is_empty() || !ready_acp_names.is_empty() {
        let mut parts = Vec::new();
        if total_providers > 0 {
            parts.push(format!("{total_providers} Gateway/Keychain provider(s)"));
        }
        if !env_keys.is_empty() {
            parts.push(format!("Env API key: {}", env_keys.join(", ")));
        }
        if !ready_acp_names.is_empty() {
            parts.push(format!("ACP ready: {}", ready_acp_names.join(", ")));
        }
        items.push(EnvCheckItem {
            id: "cred-access".to_owned(),
            category: EnvCheckCategory::Credentials,
            title: "Model & Agent Credentials".to_owned(),
            severity: EnvCheckSeverity::Ready,
            detail: parts.join(" · "),
            fix_action: None,
        });
    } else if legacy_creds_exists {
        items.push(EnvCheckItem {
            id: "cred-access".to_owned(),
            category: EnvCheckCategory::Credentials,
            title: "Model & Agent Credentials".to_owned(),
            severity: EnvCheckSeverity::Warning,
            detail: format!(
                "Found legacy {} (not yet migrated to Gateway OS Keychain).",
                legacy_creds_path.display()
            ),
            fix_action: Some(EnvFixAction::MigrateLegacyCredentials),
        });
    } else {
        items.push(EnvCheckItem {
            id: "cred-access".to_owned(),
            category: EnvCheckCategory::Credentials,
            title: "Model & Agent Credentials".to_owned(),
            severity: EnvCheckSeverity::Blocking,
            detail: "No API key, Gateway Keychain provider, or installed ACP agent detected. Add a compliant API key or install an ACP adapter below.".to_owned(),
            fix_action: Some(EnvFixAction::OpenProviders),
        });
    }

    if legacy_creds_exists && gateway_connected && gateway_ready_providers == 0 {
        items.push(EnvCheckItem {
            id: "cred-migrate".to_owned(),
            category: EnvCheckCategory::Credentials,
            title: "Legacy credentials.toml Migration".to_owned(),
            severity: EnvCheckSeverity::Warning,
            detail: "One-way rollback-safe import into OS Keychain available (original file is never deleted).".to_owned(),
            fix_action: Some(EnvFixAction::MigrateLegacyCredentials),
        });
    }

    // 3. Authorized ACP Coding Agents
    let npm_bin = find_tool_binary("npm");
    let acp_specs: &[(AgentBackend, Option<&str>, &str)] = &[
        (
            AgentBackend::AcpClaudeCode,
            Some("@agentclientprotocol/claude-agent-acp"),
            AgentBackend::AcpClaudeCode.install_hint(),
        ),
        (
            AgentBackend::AcpCodex,
            Some("@agentclientprotocol/codex-acp"),
            AgentBackend::AcpCodex.install_hint(),
        ),
        (
            AgentBackend::AcpPi,
            Some("pi-acp"),
            AgentBackend::AcpPi.install_hint(),
        ),
        (
            AgentBackend::AcpAntigravity,
            None,
            "Install official Antigravity CLI (`agy`) so `agy acp` is on PATH",
        ),
        (
            AgentBackend::AcpZcode,
            Some("zcode-acp-server"),
            AgentBackend::AcpZcode.install_hint(),
        ),
        (
            AgentBackend::AcpCodeBuddy,
            Some("@tencent-ai/codebuddy-code"),
            AgentBackend::AcpCodeBuddy.install_hint(),
        ),
    ];

    for &(backend, npm_pkg, manual_cmd) in acp_specs {
        let status = acp_statuses.iter().find(|s| s.backend == backend);
        let slug = backend
            .short_label()
            .to_ascii_lowercase()
            .replace(' ', "-");
        let id = format!("acp-{slug}");
        if let Some(st) = status
            && st.installed
        {
            let p = st
                .binary_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| backend.primary_binary().to_owned());
            items.push(EnvCheckItem {
                id,
                category: EnvCheckCategory::AcpAgents,
                title: backend.display_name().to_owned(),
                severity: EnvCheckSeverity::Ready,
                detail: format!("Installed · {p}"),
                fix_action: Some(EnvFixAction::OpenAgentsTab),
            });
        } else if let Some(pkg) = npm_pkg {
            let fix = if npm_bin.is_some() {
                EnvFixAction::InstallNpmPackage {
                    package: pkg.to_owned(),
                    binary: backend.primary_binary().to_owned(),
                }
            } else {
                EnvFixAction::CopyInstallCommand {
                    command: os_install_cmd(
                        &format!("brew install node && npm install -g {pkg}"),
                        &format!("npm install -g {pkg}"),
                    ),
                    label: "Copy Install Cmd".to_owned(),
                }
            };
            items.push(EnvCheckItem {
                id,
                category: EnvCheckCategory::AcpAgents,
                title: backend.display_name().to_owned(),
                severity: EnvCheckSeverity::OptionalMissing,
                detail: format!("`{}` not found on GUI PATH ({manual_cmd})", backend.primary_binary()),
                fix_action: Some(fix),
            });
        } else {
            items.push(EnvCheckItem {
                id,
                category: EnvCheckCategory::AcpAgents,
                title: backend.display_name().to_owned(),
                severity: EnvCheckSeverity::OptionalMissing,
                detail: format!("`{}` not found on GUI PATH · {manual_cmd}", backend.primary_binary()),
                fix_action: Some(EnvFixAction::CopyInstallCommand {
                    command: backend.command_summary().to_owned(),
                    label: "Copy Check Cmd".to_owned(),
                }),
            });
        }
    }

    // 4. Workspace & CLI Tools
    match find_tool_binary("git") {
        Some(p) => items.push(EnvCheckItem {
            id: "tool-git".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "Git".to_owned(),
            severity: EnvCheckSeverity::Ready,
            detail: format!("Installed · {}", p.display()),
            fix_action: None,
        }),
        None => items.push(EnvCheckItem {
            id: "tool-git".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "Git".to_owned(),
            severity: EnvCheckSeverity::Blocking,
            detail: "Required for Diff review, Git Worktree isolation, /compare, and Checkpoints.".to_owned(),
            fix_action: Some(EnvFixAction::CopyInstallCommand {
                command: os_install_cmd("xcode-select --install", "sudo apt-get install -y git"),
                label: "Copy Install Cmd".to_owned(),
            }),
        }),
    }

    match find_tool_binary("rg") {
        Some(p) => items.push(EnvCheckItem {
            id: "tool-rg".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "ripgrep (`rg`)".to_owned(),
            severity: EnvCheckSeverity::Ready,
            detail: format!("Installed · {}", p.display()),
            fix_action: None,
        }),
        None => items.push(EnvCheckItem {
            id: "tool-rg".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "ripgrep (`rg`)".to_owned(),
            severity: EnvCheckSeverity::OptionalMissing,
            detail: "Recommended for fast M01 exact codebase search.".to_owned(),
            fix_action: Some(EnvFixAction::CopyInstallCommand {
                command: os_install_cmd("brew install ripgrep", "sudo apt-get install -y ripgrep"),
                label: "Copy Install Cmd".to_owned(),
            }),
        }),
    }

    match find_tool_binary("sg") {
        Some(p) => items.push(EnvCheckItem {
            id: "tool-sg".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "ast-grep (`sg`)".to_owned(),
            severity: EnvCheckSeverity::Ready,
            detail: format!("Installed · {}", p.display()),
            fix_action: None,
        }),
        None => items.push(EnvCheckItem {
            id: "tool-sg".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "ast-grep (`sg`)".to_owned(),
            severity: EnvCheckSeverity::OptionalMissing,
            detail: "Optional structural AST search tool.".to_owned(),
            fix_action: Some(EnvFixAction::CopyInstallCommand {
                command: os_install_cmd("brew install ast-grep", "cargo install ast-grep"),
                label: "Copy Install Cmd".to_owned(),
            }),
        }),
    }

    match &npm_bin {
        Some(p) => items.push(EnvCheckItem {
            id: "tool-npm".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "Node.js / npm".to_owned(),
            severity: EnvCheckSeverity::Ready,
            detail: format!("Installed · {}", p.display()),
            fix_action: None,
        }),
        None => items.push(EnvCheckItem {
            id: "tool-npm".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "Node.js / npm".to_owned(),
            severity: EnvCheckSeverity::OptionalMissing,
            detail: "Needed for one-click npm installation of Claude / Codex / Pi ACP adapters.".to_owned(),
            fix_action: Some(EnvFixAction::CopyInstallCommand {
                command: os_install_cmd("brew install node", "sudo apt-get install -y nodejs npm"),
                label: "Copy Install Cmd".to_owned(),
            }),
        }),
    }

    let ca = inspect_local_ca_status();
    if ca.initialized {
        items.push(EnvCheckItem {
            id: "tool-ca".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "Local Gateway Root CA".to_owned(),
            severity: EnvCheckSeverity::Ready,
            detail: format!("Initialized · {}", ca.cert_path.display()),
            fix_action: None,
        });
    } else {
        items.push(EnvCheckItem {
            id: "tool-ca".to_owned(),
            category: EnvCheckCategory::WorkspaceTools,
            title: "Local Gateway Root CA".to_owned(),
            severity: EnvCheckSeverity::OptionalMissing,
            detail: "Optional — only needed if enabling HTTPS Gateway proxy interception.".to_owned(),
            fix_action: Some(EnvFixAction::InitLocalCa),
        });
    }

    EnvCheckReport {
        checked_at: Utc::now().format("%H:%M:%S").to_string(),
        items,
    }
}

/// Runs `npm install -g <package>` using the GUI-enriched PATH (strictly for official ACP adapters).
pub fn run_npm_global_install_blocking(package: &str, binary: &str) -> Result<String, String> {
    let npm = find_tool_binary("npm")
        .ok_or_else(|| "npm not found on PATH (install Node.js first)".to_owned())?;
    let out = Command::new(&npm)
        .env("PATH", enriched_gui_path())
        .args(["install", "-g", package])
        .output()
        .map_err(|e| format!("failed running npm install -g {package}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        return Err(if !stderr.is_empty() {
            stderr.chars().take(260).collect()
        } else if !stdout.is_empty() {
            stdout.chars().take(260).collect()
        } else {
            format!("npm install -g {package} exited with failure")
        });
    }
    if let Some(found) = find_tool_binary(binary) {
        Ok(format!("Installed {package} -> {}", found.display()))
    } else {
        Ok(format!(
            "Installed {package} (re-check PATH if `{binary}` is in a custom npm prefix)"
        ))
    }
}

/// Runs one-way rollback-safe `qioqio-harness auth migrate-gateway --apply --json`.
pub fn run_migrate_legacy_credentials_blocking() -> Result<String, String> {
    let bin = find_qioqio_harness_bin()
        .ok_or_else(|| "qioqio-harness binary not found".to_owned())?;
    let out = Command::new(&bin)
        .env("PATH", enriched_gui_path())
        .args(["auth", "migrate-gateway", "--apply", "--json"])
        .output()
        .map_err(|e| format!("failed launching auth migrate-gateway: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "auth migrate-gateway failed".to_owned()
        } else {
            stderr.chars().take(260).collect()
        });
    }
    Ok("Migrated credentials into Gateway OS Keychain (legacy file kept intact).".to_owned())
}

/// Kind of locally discovered credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectedCredentialKind {
    ApiKey,
    OAuthSubscription,
    LocalServer,
}

impl DetectedCredentialKind {
    #[must_use]
    pub fn badge_label(self) -> &'static str {
        self.badge_label_for(Locale::EnUs)
    }

    #[must_use]
    pub const fn badge_label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::ApiKey => "API Key",
            Self::OAuthSubscription => "OAuth",
            Self::LocalServer => tr(locale, "Local", "本地"),
        }
    }
}

/// One locally discovered API credential, OAuth subscription session, or local model server
/// ready for 1-click import into `qioqiod` OS Keychain / SubscriptionStore.
///
/// Anti-abuse redline (AGENTS.md): strictly excludes Antigravity (`antigravity` / `agy`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedLocalCredential {
    pub kind: DetectedCredentialKind,
    pub provider_id: String,
    pub display_name: String,
    pub base_url: String,
    pub protocol: String,
    pub local: bool,
    pub source_label: String,
    pub masked_key: String,
    pub api_key: Option<String>,
    pub refresh_token: Option<String>,
    pub adapter_id: Option<String>,
    pub account_identity: Option<String>,
    pub plan_type: Option<String>,
    pub models: Vec<String>,
}

/// Masks a raw API key for safe UI display (never exposes full secret).
#[must_use]
pub fn mask_api_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".to_owned();
    }
    let prefix: String = chars.iter().take(6).collect();
    let suffix: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{prefix}…{suffix}")
}

fn provider_defaults_for_id(
    raw_id: &str,
) -> (&'static str, &'static str, &'static str, &'static str) {
    let lower = raw_id.trim().to_ascii_lowercase();
    if lower.contains("anthropic") || lower.contains("claude") {
        (
            "anthropic",
            "Anthropic",
            "https://api.anthropic.com",
            "anthropic",
        )
    } else if lower.contains("openrouter") || lower.contains("open_router") {
        (
            "openrouter",
            "OpenRouter",
            "https://openrouter.ai/api/v1",
            "openai-compat",
        )
    } else if lower.contains("openai") {
        (
            "openai",
            "OpenAI",
            "https://api.openai.com/v1",
            "openai-compat",
        )
    } else if lower.contains("deepseek") {
        (
            "deepseek",
            "DeepSeek",
            "https://api.deepseek.com/v1",
            "openai-compat",
        )
    } else if lower.contains("gemini") || lower.contains("google") {
        (
            "google-gemini",
            "Google Gemini",
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "openai-compat",
        )
    } else if lower.contains("zhipu") || lower.contains("bigmodel") || lower.contains("glm") {
        let url = if lower.contains("coding") {
            "https://open.bigmodel.cn/api/coding/paas/v4"
        } else {
            "https://open.bigmodel.cn/api/paas/v4"
        };
        (
            "bigmodel-glm",
            "BigModel (GLM Official)",
            url,
            "openai-compat",
        )
    } else if lower.contains("moonshot") || lower.contains("kimi") {
        (
            "moonshot",
            "Moonshot (Kimi)",
            "https://api.moonshot.cn/v1",
            "openai-compat",
        )
    } else if lower.contains("minimax") {
        (
            "minimax",
            "MiniMax",
            "https://api.minimax.chat/v1",
            "openai-compat",
        )
    } else if lower.contains("volcengine") {
        (
            "volcengine",
            "Volcengine Ark",
            "https://ark.cn-beijing.volces.com/api/v3",
            "openai-compat",
        )
    } else if lower.contains("siliconflow") {
        (
            "siliconflow",
            "SiliconFlow",
            "https://api.siliconflow.cn/v1",
            "openai-compat",
        )
    } else if lower.contains("qwen") || lower.contains("dashscope") {
        (
            "dashscope-qwen",
            "Alibaba Qwen (DashScope)",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            "openai-compat",
        )
    } else if lower.contains("opencode-go") {
        (
            "opencode-go",
            "OpenCode Go",
            "https://opencode.ai/zen/v1",
            "anthropic",
        )
    } else {
        ("custom", "Custom Provider", "", "openai-compat")
    }
}

/// Hard anti-abuse redline (AGENTS.md): applies strictly to Antigravity only.
#[must_use]
pub fn is_forbidden_abuse_provider_id(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains("antigravity") || lower == "agy" || lower.starts_with("agy-") || lower.starts_with("agy_")
}

fn slugify_cred_id(raw: &str, fallback: &str) -> String {
    let slug: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Decodes unverified JWT payload claims solely for non-secret UI display (email / plan).
fn decode_jwt_display_claims(jwt: &str) -> (Option<String>, Option<String>) {
    let mut parts = jwt.split('.');
    let _header = parts.next();
    let Some(payload_b64) = parts.next() else {
        return (None, None);
    };
    let decoded = base64_url_decode(payload_b64);
    let Some(bytes) = decoded else {
        return (None, None);
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return (None, None);
    };
    let email = val
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let plan = val
        .pointer("/https:~1~1api.openai.com~1auth/chatgpt_plan_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    (email, plan)
}

fn base64_url_decode(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'-' | b'+' => Some(62),
            b'_' | b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut i = 0;
    while i < clean.len() {
        let a = val(clean[i])?;
        let bv = val(*clean.get(i + 1)?)?;
        out.push((a << 2) | (bv >> 4));
        if let Some(&c) = clean.get(i + 2) {
            let cv = val(c)?;
            out.push((bv << 4) | (cv >> 2));
            if let Some(&d) = clean.get(i + 3) {
                let dv = val(d)?;
                out.push((cv << 6) | dv);
            }
        }
        i += 4;
    }
    Some(out)
}

/// Parses explicit `api_key` entries from a QioQio `credentials.toml` document.
/// Strictly ignores Antigravity reverse-proxy entries per AGENTS.md.
#[must_use]
pub fn parse_qioqio_credentials_toml(raw: &str) -> Vec<DetectedLocalCredential> {
    let Ok(doc) = toml::from_str::<toml::Value>(raw) else {
        return Vec::new();
    };
    let Some(providers) = doc.get("providers").and_then(toml::Value::as_table) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (prov_key, val) in providers {
        if is_forbidden_abuse_provider_id(prov_key) {
            continue;
        }
        let Some(tbl) = val.as_table() else {
            continue;
        };
        let Some(api_key) = tbl
            .get("api_key")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let (def_id, def_name, def_url, def_proto) = provider_defaults_for_id(prov_key);
        let provider_id = if def_id == "custom" {
            prov_key.trim().to_ascii_lowercase()
        } else {
            def_id.to_owned()
        };
        let display_name = if def_id == "custom" {
            prov_key.trim().to_owned()
        } else {
            def_name.to_owned()
        };
        let base_url = tbl
            .get("base_url")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| def_url.to_owned());
        if base_url.is_empty() {
            continue;
        }
        let protocol = tbl
            .get("adapter_kind")
            .and_then(toml::Value::as_str)
            .map(|a| {
                if a.eq_ignore_ascii_case("anthropic") {
                    "anthropic".to_owned()
                } else {
                    "openai-compat".to_owned()
                }
            })
            .unwrap_or_else(|| def_proto.to_owned());

        out.push(DetectedLocalCredential {
            kind: DetectedCredentialKind::ApiKey,
            provider_id,
            display_name,
            base_url,
            protocol,
            local: false,
            source_label: "~/.qioqio/credentials.toml".to_owned(),
            masked_key: mask_api_key(api_key),
            api_key: Some(api_key.to_owned()),
            refresh_token: None,
            adapter_id: None,
            account_identity: None,
            plan_type: None,
            models: Vec::new(),
        });
    }
    out
}

/// Scans a Claude Code config directory (`$CLAUDE_CONFIG_DIR` or `~/.claude`) for:
/// 1. `settings.json` (`env.ANTHROPIC_AUTH_TOKEN` / `ANTHROPIC_API_KEY`, `ANTHROPIC_BASE_URL`, `ANTHROPIC_MODEL`)
/// 2. `.credentials.json` (`claudeAiOauth.{accessToken, refreshToken, subscriptionType}` and top-level API key)
#[must_use]
pub fn scan_claude_code_dir(dir: &std::path::Path) -> Vec<DetectedLocalCredential> {
    let mut out = Vec::new();

    let creds_path = dir.join(".credentials.json");
    if let Ok(raw) = std::fs::read_to_string(&creds_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
    {
        if let Some(oauth) = val.get("claudeAiOauth").and_then(Value::as_object)
            && let Some(access) = oauth
                .get("accessToken")
                .or_else(|| oauth.get("access_token"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let refresh = oauth
                .get("refreshToken")
                .or_else(|| oauth.get("refresh_token"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let sub_type = oauth
                .get("subscriptionType")
                .or_else(|| oauth.get("subscription_type"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            out.push(DetectedLocalCredential {
                kind: DetectedCredentialKind::OAuthSubscription,
                provider_id: "claude-code-oauth".to_owned(),
                display_name: "Claude Code (OAuth)".to_owned(),
                base_url: "https://api.anthropic.com".to_owned(),
                protocol: "anthropic".to_owned(),
                local: false,
                source_label: "Claude Code · ~/.claude/.credentials.json".to_owned(),
                masked_key: mask_api_key(access),
                api_key: Some(access.to_owned()),
                refresh_token: refresh,
                adapter_id: Some("claude_oauth".to_owned()),
                account_identity: sub_type.clone(),
                plan_type: sub_type,
                models: vec![
                    "claude-sonnet-4-6".to_owned(),
                    "claude-opus-4-6".to_owned(),
                    "claude-haiku-4-5".to_owned(),
                ],
            });
        }
        if let Some(key) = val
            .get("apiKey")
            .or_else(|| val.get("ANTHROPIC_API_KEY"))
            .or_else(|| val.get("anthropicApiKey"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "claude-code-api".to_owned(),
                display_name: "Claude Code API".to_owned(),
                base_url: "https://api.anthropic.com".to_owned(),
                protocol: "anthropic".to_owned(),
                local: false,
                source_label: "Claude Code · ~/.claude/.credentials.json".to_owned(),
                masked_key: mask_api_key(key),
                api_key: Some(key.to_owned()),
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: Vec::new(),
            });
        }
    }

    let settings_path = dir.join("settings.json");
    if let Ok(raw) = std::fs::read_to_string(&settings_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
    {
        let env_obj = val.get("env").and_then(Value::as_object);
        let key = env_obj
            .and_then(|e| {
                e.get("ANTHROPIC_AUTH_TOKEN")
                    .or_else(|| e.get("ANTHROPIC_API_KEY"))
                    .and_then(Value::as_str)
            })
            .or_else(|| {
                val.get("ANTHROPIC_AUTH_TOKEN")
                    .or_else(|| val.get("ANTHROPIC_API_KEY"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(api_key) = key {
            let base_url = env_obj
                .and_then(|e| e.get("ANTHROPIC_BASE_URL").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("https://api.anthropic.com")
                .to_owned();
            let mut models = Vec::new();
            if let Some(e) = env_obj {
                for field in [
                    "ANTHROPIC_MODEL",
                    "ANTHROPIC_DEFAULT_SONNET_MODEL",
                    "ANTHROPIC_DEFAULT_OPUS_MODEL",
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                ] {
                    if let Some(m) = e
                        .get(field)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && !models.iter().any(|x| x == m)
                    {
                        models.push(m.to_owned());
                    }
                }
            }
            out.push(DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "claude-code-settings".to_owned(),
                display_name: "Claude Code (settings.json)".to_owned(),
                base_url,
                protocol: "anthropic".to_owned(),
                local: false,
                source_label: "Claude Code · ~/.claude/settings.json".to_owned(),
                masked_key: mask_api_key(api_key),
                api_key: Some(api_key.to_owned()),
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models,
            });
        }
    }

    out
}

/// Scans a Codex CLI config directory (`$CODEX_HOME` or `~/.codex`) for:
/// 1. `auth.json` (`tokens.{access_token, refresh_token, id_token, account_id}` ChatGPT OAuth & `OPENAI_API_KEY`)
/// 2. `config.toml` (`model`, `base_url` / `[model_providers.<active>].base_url`)
#[must_use]
pub fn scan_codex_dir(dir: &std::path::Path) -> Vec<DetectedLocalCredential> {
    let mut out = Vec::new();

    let mut base_url_hint: Option<String> = None;
    let mut model_hint: Option<String> = None;
    let cfg_path = dir.join("config.toml");
    if let Ok(raw) = std::fs::read_to_string(&cfg_path)
        && let Ok(tbl) = toml::from_str::<toml::Table>(&raw)
    {
        model_hint = tbl
            .get("model")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        base_url_hint = tbl
            .get("base_url")
            .or_else(|| tbl.get("openai_base_url"))
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if base_url_hint.is_none()
            && let Some(mp_name) = tbl.get("model_provider").and_then(toml::Value::as_str)
            && let Some(mp_tbl) = tbl
                .get("model_providers")
                .and_then(toml::Value::as_table)
                .and_then(|m| m.get(mp_name))
                .and_then(toml::Value::as_table)
        {
            base_url_hint = mp_tbl
                .get("base_url")
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
    }

    let auth_path = dir.join("auth.json");
    if let Ok(raw) = std::fs::read_to_string(&auth_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
    {
        if let Some(api_key) = val
            .get("OPENAI_API_KEY")
            .or_else(|| val.get("api_key"))
            .or_else(|| val.get("apiKey"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: "codex-api".to_owned(),
                display_name: "Codex CLI (API Key)".to_owned(),
                base_url: base_url_hint
                    .clone()
                    .unwrap_or_else(|| "https://api.openai.com/v1".to_owned()),
                protocol: "openai-compat".to_owned(),
                local: false,
                source_label: "Codex CLI · ~/.codex/auth.json".to_owned(),
                masked_key: mask_api_key(api_key),
                api_key: Some(api_key.to_owned()),
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models: model_hint.clone().into_iter().collect(),
            });
        }

        if let Some(tokens) = val.get("tokens").and_then(Value::as_object)
            && let Some(access_token) = tokens
                .get("access_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let refresh_token = tokens
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let id_token = tokens
                .get("id_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let (jwt_email, jwt_plan) = id_token
                .map(decode_jwt_display_claims)
                .filter(|(e, p)| e.is_some() || p.is_some())
                .unwrap_or_else(|| decode_jwt_display_claims(access_token));
            let account_id = tokens
                .get("account_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let identity = jwt_email.or(account_id);
            let display_name = match &jwt_plan {
                Some(plan) => format!("Codex / ChatGPT OAuth ({plan})"),
                None => "Codex / ChatGPT OAuth".to_owned(),
            };
            let mut models = vec![
                "gpt-5.4".to_owned(),
                "gpt-5.3-codex".to_owned(),
                "gpt-5.2-codex".to_owned(),
            ];
            if let Some(m) = model_hint
                && !models.contains(&m)
            {
                models.insert(0, m);
            }
            out.push(DetectedLocalCredential {
                kind: DetectedCredentialKind::OAuthSubscription,
                provider_id: "codex-chatgpt-oauth".to_owned(),
                display_name,
                base_url: "https://chatgpt.com/backend-api/codex".to_owned(),
                protocol: "openai-compat".to_owned(),
                local: false,
                source_label: "Codex CLI · ~/.codex/auth.json".to_owned(),
                masked_key: identity
                    .clone()
                    .unwrap_or_else(|| mask_api_key(access_token)),
                api_key: Some(access_token.to_owned()),
                refresh_token,
                adapter_id: Some("openai_chatgpt".to_owned()),
                account_identity: identity,
                plan_type: jwt_plan,
                models,
            });
        }
    }

    out
}

fn collect_zcode_models_from_value(val: &Value, out: &mut Vec<String>) {
    let mut push = |s: &str| {
        let clean = s.trim();
        if !clean.is_empty() && !out.iter().any(|x| x == clean) {
            out.push(clean.to_owned());
        }
    };
    match val {
        Value::String(s) => push(s),
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push(s);
                } else if let Some(obj) = item.as_object()
                    && let Some(id) = obj
                        .get("id")
                        .or_else(|| obj.get("modelId"))
                        .or_else(|| obj.get("model"))
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str)
                {
                    push(id);
                }
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if v.get("enabled").and_then(Value::as_bool) == Some(false) {
                    continue;
                }
                if let Some(id) = v
                    .get("id")
                    .or_else(|| v.get("modelId"))
                    .and_then(Value::as_str)
                {
                    push(id);
                } else {
                    push(k);
                }
            }
        }
        _ => {}
    }
}

/// Scans a ZCode home directory (`$ZCODE_HOME` or `~/.zcode`) for:
/// 1. `v2/provider_config.json` (`config.providerConfigRules.providerRules[]`)
/// 2. `v2/config.json` (`provider.<id>.options.{apiKey, baseURL}`)
#[must_use]
pub fn scan_zcode_dir(dir: &std::path::Path) -> Vec<DetectedLocalCredential> {
    let mut out = Vec::new();
    let v2 = dir.join("v2");

    let provider_cfg_path = v2.join("provider_config.json");
    if let Ok(raw) = std::fs::read_to_string(&provider_cfg_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(rules) = val
            .pointer("/config/providerConfigRules/providerRules")
            .and_then(Value::as_array)
    {
        for rule in rules {
            let Some(obj) = rule.as_object() else {
                continue;
            };
            if obj.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let raw_id = obj
                .get("providerId")
                .and_then(Value::as_str)
                .unwrap_or("zcode-provider");
            let template_id = obj
                .get("templateId")
                .and_then(Value::as_str)
                .unwrap_or(raw_id);
            if is_forbidden_abuse_provider_id(raw_id) || is_forbidden_abuse_provider_id(template_id)
            {
                continue;
            }
            let Some(cfg) = obj.get("config").and_then(Value::as_object) else {
                continue;
            };
            let access = cfg.get("access").and_then(Value::as_object);
            let Some(api_key) = access
                .and_then(|a| {
                    a.get("apiKey")
                        .or_else(|| a.get("api_key"))
                        .or_else(|| a.get("authToken"))
                        .or_else(|| a.get("token"))
                        .or_else(|| a.get("accessToken"))
                })
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let api_obj = cfg.get("api").and_then(Value::as_object);
            let (_, _, def_url, def_proto) = provider_defaults_for_id(template_id);
            let base_url = api_obj
                .and_then(|a| {
                    a.get("baseUrl")
                        .or_else(|| a.get("baseURL"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| def_url.to_owned());
            if base_url.is_empty() {
                continue;
            }
            let api_type = api_obj
                .and_then(|a| a.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let protocol = if api_type.contains("anthropic")
                || template_id.to_ascii_lowercase().contains("messages")
            {
                "anthropic".to_owned()
            } else if api_type.contains("gemini") {
                "gemini".to_owned()
            } else if !api_type.is_empty() {
                "openai-compat".to_owned()
            } else {
                def_proto.to_owned()
            };
            let display_name = obj
                .get("providerName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(raw_id);
            let provider_id = format!("zcode-{}", slugify_cred_id(raw_id, "provider"));
            let mut models = Vec::new();
            for field in [
                "personalModelIds",
                "modelOrder",
                "models",
                "modelList",
                "availableModels",
                "customModels",
                "defaultModel",
            ] {
                if let Some(mv) = cfg.get(field) {
                    collect_zcode_models_from_value(mv, &mut models);
                }
            }
            out.push(DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id,
                display_name: format!("{display_name} (ZCode)"),
                base_url,
                protocol,
                local: false,
                source_label: "ZCode · ~/.zcode/v2/provider_config.json".to_owned(),
                masked_key: mask_api_key(api_key),
                api_key: Some(api_key.to_owned()),
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models,
            });
        }
    }

    let cfg_path = v2.join("config.json");
    if let Ok(raw) = std::fs::read_to_string(&cfg_path)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(providers) = val.get("provider").and_then(Value::as_object)
    {
        for (key, pval) in providers {
            if is_forbidden_abuse_provider_id(key) {
                continue;
            }
            let Some(obj) = pval.as_object() else {
                continue;
            };
            let opts = obj.get("options").and_then(Value::as_object);
            let Some(api_key) = opts
                .and_then(|o| {
                    o.get("apiKey")
                        .or_else(|| o.get("api_key"))
                        .or_else(|| o.get("authToken"))
                        .or_else(|| o.get("token"))
                })
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let (_, _, def_url, def_proto) = provider_defaults_for_id(key);
            let base_url = opts
                .and_then(|o| o.get("baseURL").or_else(|| o.get("baseUrl")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| def_url.to_owned());
            if base_url.is_empty() {
                continue;
            }
            let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("");
            let protocol = if kind.eq_ignore_ascii_case("anthropic") {
                "anthropic".to_owned()
            } else if kind.eq_ignore_ascii_case("gemini") {
                "gemini".to_owned()
            } else if !kind.is_empty() {
                "openai-compat".to_owned()
            } else {
                def_proto.to_owned()
            };
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(key);
            let mut models = Vec::new();
            for field in ["models", "modelList", "availableModels", "defaultModel"] {
                if let Some(mv) = obj.get(field) {
                    collect_zcode_models_from_value(mv, &mut models);
                }
            }
            out.push(DetectedLocalCredential {
                kind: DetectedCredentialKind::ApiKey,
                provider_id: format!("zcode-cfg-{}", slugify_cred_id(key, "provider")),
                display_name: format!("{name} (ZCode)"),
                base_url,
                protocol,
                local: false,
                source_label: "ZCode · ~/.zcode/v2/config.json".to_owned(),
                masked_key: mask_api_key(api_key),
                api_key: Some(api_key.to_owned()),
                refresh_token: None,
                adapter_id: None,
                account_identity: None,
                plan_type: None,
                models,
            });
        }
    }

    out
}

fn probe_loopback_port(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok()
}

/// Scans local credential sources on the host machine:
/// 1. Claude Code (`$CLAUDE_CONFIG_DIR` / `~/.claude/{.credentials.json, settings.json}`)
/// 2. Codex CLI (`$CODEX_HOME` / `~/.codex/{auth.json, config.toml}`)
/// 3. ZCode (`$ZCODE_HOME` / `~/.zcode/v2/{provider_config.json, config.json}`)
/// 4. Official provider environment variables (`*_API_KEY`)
/// 5. User's own `$QIOQIO_HOME/credentials.toml`
/// 6. Local unauthenticated Ollama (`127.0.0.1:11434`) and LM Studio (`127.0.0.1:1234`)
///
/// Strictly excludes Antigravity reverse-proxy / token extraction per AGENTS.md.
#[must_use]
pub fn scan_local_compliant_credentials() -> Vec<DetectedLocalCredential> {
    let mut found: Vec<DetectedLocalCredential> = Vec::new();
    let mut seen_keys = std::collections::HashSet::new();

    let mut push_unique = |cred: DetectedLocalCredential| {
        if is_forbidden_abuse_provider_id(&cred.provider_id) {
            return;
        }
        let dedup_key = format!(
            "{:?}::{}::{}",
            cred.kind,
            cred.provider_id.to_ascii_lowercase(),
            cred.base_url.trim_end_matches('/').to_ascii_lowercase()
        );
        if seen_keys.insert(dedup_key) {
            found.push(cred);
        }
    };

    let home_dir = std::env::var("HOME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    // 1. Codex CLI (`$CODEX_HOME` or `~/.codex`) — prioritize OAuth & API keys
    let codex_dir = std::env::var("CODEX_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir.as_ref().map(|h| h.join(".codex")));
    if let Some(dir) = codex_dir {
        for cred in scan_codex_dir(&dir) {
            push_unique(cred);
        }
    }

    // 2. Claude Code (`$CLAUDE_CONFIG_DIR` or `~/.claude`)
    let claude_dir = std::env::var("CLAUDE_CONFIG_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir.as_ref().map(|h| h.join(".claude")));
    if let Some(dir) = claude_dir {
        for cred in scan_claude_code_dir(&dir) {
            push_unique(cred);
        }
    }

    // 3. ZCode (`$ZCODE_HOME` or `~/.zcode`)
    let zcode_dir = std::env::var("ZCODE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir.as_ref().map(|h| h.join(".zcode")));
    if let Some(dir) = zcode_dir {
        for cred in scan_zcode_dir(&dir) {
            push_unique(cred);
        }
    }

    // 4. Official provider environment variables
    const ENV_SPECS: &[(&str, &str)] = &[
        ("ANTHROPIC_API_KEY", "anthropic"),
        ("OPENAI_API_KEY", "openai"),
        ("OPENROUTER_API_KEY", "openrouter"),
        ("DEEPSEEK_API_KEY", "deepseek"),
        ("GEMINI_API_KEY", "gemini"),
        ("GOOGLE_API_KEY", "gemini"),
        ("ZHIPU_API_KEY", "zhipu"),
        ("BIGMODEL_API_KEY", "zhipu"),
        ("MOONSHOT_API_KEY", "moonshot"),
        ("MINIMAX_API_KEY", "minimax"),
    ];
    for &(env_var, hint) in ENV_SPECS {
        if let Ok(raw) = std::env::var(env_var) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let (pid, name, url, proto) = provider_defaults_for_id(hint);
                push_unique(DetectedLocalCredential {
                    kind: DetectedCredentialKind::ApiKey,
                    provider_id: pid.to_owned(),
                    display_name: name.to_owned(),
                    base_url: url.to_owned(),
                    protocol: proto.to_owned(),
                    local: false,
                    source_label: format!("Env · {env_var}"),
                    masked_key: mask_api_key(trimmed),
                    api_key: Some(trimmed.to_owned()),
                    refresh_token: None,
                    adapter_id: None,
                    account_identity: None,
                    plan_type: None,
                    models: Vec::new(),
                });
            }
        }
    }

    // 5. User's own `~/.qioqio/credentials.toml`
    let mut cred_candidates = vec![qioqio_home_dir().join("credentials.toml")];
    if let Some(ref home) = home_dir {
        let dot_qio = home.join(".qioqio/credentials.toml");
        if !cred_candidates.contains(&dot_qio) {
            cred_candidates.push(dot_qio);
        }
    }
    for path in cred_candidates {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            for cred in parse_qioqio_credentials_toml(&raw) {
                push_unique(cred);
            }
        }
    }

    // 6. Local loopback model servers (Ollama / LM Studio)
    if probe_loopback_port(11434) {
        push_unique(DetectedLocalCredential {
            kind: DetectedCredentialKind::LocalServer,
            provider_id: "local-ollama".to_owned(),
            display_name: "Local Ollama".to_owned(),
            base_url: "http://127.0.0.1:11434/v1".to_owned(),
            protocol: "openai-compat".to_owned(),
            local: true,
            source_label: "Local · 127.0.0.1:11434".to_owned(),
            masked_key: "No key required".to_owned(),
            api_key: None,
            refresh_token: None,
            adapter_id: None,
            account_identity: None,
            plan_type: None,
            models: Vec::new(),
        });
    }
    if probe_loopback_port(1234) {
        push_unique(DetectedLocalCredential {
            kind: DetectedCredentialKind::LocalServer,
            provider_id: "local-lmstudio".to_owned(),
            display_name: "LM Studio".to_owned(),
            base_url: "http://127.0.0.1:1234/v1".to_owned(),
            protocol: "openai-compat".to_owned(),
            local: true,
            source_label: "Local · 127.0.0.1:1234".to_owned(),
            masked_key: "No key required".to_owned(),
            api_key: None,
            refresh_token: None,
            adapter_id: None,
            account_identity: None,
            plan_type: None,
            models: Vec::new(),
        });
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_qioqio_credentials_toml_imports_keys_and_blocks_antigravity_only() {
        let sample = r#"
[providers.openrouter]
api_key = "sk-or-v1-example-secret-1234"

[providers.antigravity-proxy]
api_key = "should-be-ignored"
"#;
        let parsed = parse_qioqio_credentials_toml(sample);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].provider_id, "openrouter");
        assert_eq!(parsed[0].base_url, "https://openrouter.ai/api/v1");
        assert_eq!(parsed[0].masked_key, "sk-or-…1234");
    }

    #[test]
    fn scans_real_claude_codex_and_zcode_credential_formats() {
        let root = std::env::temp_dir().join(format!(
            "qioqio-desktop-scan-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let claude = root.join(".claude");
        let codex = root.join(".codex");
        let zcode_v2 = root.join(".zcode/v2");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::create_dir_all(&zcode_v2).unwrap();

        std::fs::write(
            claude.join("settings.json"),
            r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"sk-ant-relay-99887766","ANTHROPIC_BASE_URL":"https://relay.example/anthropic","ANTHROPIC_MODEL":"claude-sonnet-4-6"}}"#,
        )
        .unwrap();
        std::fs::write(
            claude.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-abcdef1234","refreshToken":"sk-ant-ort01-refresh99","subscriptionType":"max"}}"#,
        )
        .unwrap();
        std::fs::write(
            codex.join("auth.json"),
            r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{"access_token":"eyJhbGciOiJub25lIn0.eyJlbWFpbCI6InVzZXJAZXhhbXBsZS5jb20iLCJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9wbGFuX3R5cGUiOiJwcm8ifX0.sig","refresh_token":"rt_codex_123","account_id":"acct-1"}}"#,
        )
        .unwrap();
        std::fs::write(
            zcode_v2.join("provider_config.json"),
            r#"{"schemaVersion":1,"config":{"providerConfigRules":{"providerRules":[{"providerId":"deepseek","templateId":"deepseek","providerName":"DeepSeek","config":{"access":{"type":"api-key","apiKey":"sk-ds-1234567890"},"modelOrder":["deepseek-chat"]}},{"providerId":"disabled-one","providerName":"Off","enabled":false,"config":{"access":{"type":"api-key","apiKey":"sk-skip"}}}]}}}"#,
        )
        .unwrap();

        let claude_creds = scan_claude_code_dir(&claude);
        assert_eq!(claude_creds.len(), 2);
        assert!(claude_creds.iter().any(|c| c.kind == DetectedCredentialKind::OAuthSubscription && c.adapter_id.as_deref() == Some("claude_oauth")));
        assert!(claude_creds.iter().any(|c| c.kind == DetectedCredentialKind::ApiKey && c.base_url == "https://relay.example/anthropic"));

        let codex_creds = scan_codex_dir(&codex);
        assert_eq!(codex_creds.len(), 1);
        assert_eq!(codex_creds[0].kind, DetectedCredentialKind::OAuthSubscription);
        assert_eq!(codex_creds[0].adapter_id.as_deref(), Some("openai_chatgpt"));
        assert_eq!(codex_creds[0].account_identity.as_deref(), Some("user@example.com"));
        assert_eq!(codex_creds[0].plan_type.as_deref(), Some("pro"));

        let zcode_creds = scan_zcode_dir(&root.join(".zcode"));
        assert_eq!(zcode_creds.len(), 1);
        assert_eq!(zcode_creds[0].display_name, "DeepSeek (ZCode)");
        assert_eq!(zcode_creds[0].base_url, "https://api.deepseek.com/v1");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn env_self_check_produces_structured_honest_report() {
        let report = run_env_self_check_blocking(false, None, 0);
        assert!(!report.checked_at.is_empty());
        assert!(report.items.iter().any(|i| i.id == "core-harness"));
        assert!(report.items.iter().any(|i| i.id == "core-qioqiod"));
        assert!(report.items.iter().any(|i| i.id == "cred-access"));
        assert!(report.items.iter().any(|i| i.id == "tool-git"));
        assert!(report.items.iter().any(|i| i.id.starts_with("acp-claude")));
        assert_eq!(
            report.ready_count()
                + report.blocking_count()
                + report.warning_count()
                + report.optional_missing_count(),
            report.items.len()
        );
    }
}
