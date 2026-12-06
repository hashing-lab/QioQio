//! Honest environment self-check & one-click repair engine for QioQio Desktop.
//!
//! Never fabricates "Ready" status: probes real binaries (`qioqio-harness`, `qioqiod`,
//! authorized ACP adapters, `git`, `rg`, `sg`, `npm`), real credentials/providers, and
//! local Root CA state, exposing safe one-click repair or copyable install commands.

use std::path::PathBuf;
use std::process::Command;

use chrono::Utc;
use serde_json::Value;

use crate::infra::service::{
    AgentBackend, find_tool_binary, inspect_local_ca_status, probe_local_acp_backends,
    qioqio_home_dir,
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
        match self {
            Self::CoreRuntime => "Core Runtime",
            Self::Credentials => "Credentials & Model Access",
            Self::AcpAgents => "ACP Coding Agents",
            Self::WorkspaceTools => "Workspace & CLI Tools",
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
        match self {
            Self::Ready => "Ready",
            Self::Blocking => "Blocking",
            Self::Warning => "Attention",
            Self::OptionalMissing => "Optional",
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
        match self {
            Self::StartDaemon => "Start qioqiod".to_owned(),
            Self::OpenProviders => "Add API Key".to_owned(),
            Self::MigrateLegacyCredentials => "Migrate to Keychain".to_owned(),
            Self::InstallNpmPackage { .. } => "Install via npm".to_owned(),
            Self::InitLocalCa => "Init Root CA".to_owned(),
            Self::CopyInstallCommand { label, .. } => label.clone(),
            Self::OpenAgentsTab => "Select Agent".to_owned(),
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

fn find_sibling_or_path(bin: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    find_tool_binary(bin)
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

    let qioqiod_bin = find_sibling_or_path("qioqiod");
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
    let legacy_creds_path = qioqio_home_dir().join("credentials.toml");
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
            Some("@zed-industries/claude-agent-acp"),
            "npm install -g @zed-industries/claude-agent-acp",
        ),
        (
            AgentBackend::AcpCodex,
            Some("@zed-industries/codex-acp"),
            "npm install -g @zed-industries/codex-acp",
        ),
        (
            AgentBackend::AcpPi,
            Some("pi-acp"),
            "npm install -g pi-acp",
        ),
        (
            AgentBackend::AcpAntigravity,
            None,
            "Install official Antigravity CLI (`agy`) so `agy acp` is on PATH",
        ),
        (
            AgentBackend::AcpZcode,
            None,
            "Install official ZCode CLI so `zcode-acp-server` is on PATH",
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

/// One compliant locally discovered API credential or local model server ready for 1-click import
/// into `qioqiod` OS Keychain.
///
/// Compliance boundary: ONLY scans official provider environment variables, the user's own
/// `$QIOQIO_HOME/credentials.toml` explicit `api_key` entries, and unauthenticated local loopback
/// servers (Ollama / LM Studio). NEVER reads third-party IDE/CLI OAuth tokens or encrypted stores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedLocalCredential {
    pub provider_id: String,
    pub display_name: String,
    pub base_url: String,
    pub protocol: String,
    pub local: bool,
    pub source_label: String,
    pub masked_key: String,
    pub api_key: Option<String>,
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
        (
            "bigmodel-glm",
            "BigModel (GLM Official)",
            "https://open.bigmodel.cn/api/coding/paas/v4",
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
    } else {
        ("custom", "Custom Provider", "", "openai-compat")
    }
}

fn is_forbidden_abuse_provider_id(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.contains("antigravity")
        || lower.contains("cursor")
        || lower.contains("workbuddy")
        || lower.contains("codex-cli")
        || lower.contains("claude-code")
}

/// Parses compliant explicit `api_key` entries from a QioQio `credentials.toml` document.
/// Strictly ignores `external_ref` and any forbidden third-party subscription/IDE proxy entries.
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
        // Never follow external_ref into third-party IDE/CLI token files.
        if tbl
            .get("external_ref")
            .and_then(toml::Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            continue;
        }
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
            provider_id,
            display_name,
            base_url,
            protocol,
            local: false,
            source_label: "~/.qioqio/credentials.toml".to_owned(),
            masked_key: mask_api_key(api_key),
            api_key: Some(api_key.to_owned()),
        });
    }
    out
}

fn probe_loopback_port(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok()
}

/// Scans compliant local credential sources on the host machine:
/// 1. Standard official provider environment variables (`*_API_KEY`)
/// 2. User's own `$QIOQIO_HOME/credentials.toml` explicit `api_key` entries
/// 3. Local unauthenticated Ollama (`127.0.0.1:11434`) and LM Studio (`127.0.0.1:1234`) servers
#[must_use]
pub fn scan_local_compliant_credentials() -> Vec<DetectedLocalCredential> {
    let mut found: Vec<DetectedLocalCredential> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    // 1. Official provider environment variables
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
                if seen_ids.insert(pid.to_owned()) {
                    found.push(DetectedLocalCredential {
                        provider_id: pid.to_owned(),
                        display_name: name.to_owned(),
                        base_url: url.to_owned(),
                        protocol: proto.to_owned(),
                        local: false,
                        source_label: format!("Env · {env_var}"),
                        masked_key: mask_api_key(trimmed),
                        api_key: Some(trimmed.to_owned()),
                    });
                }
            }
        }
    }

    // 2. User's own `~/.qioqio/credentials.toml` (explicit API keys only)
    let mut cred_candidates = vec![qioqio_home_dir().join("credentials.toml")];
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        let dot_qio = std::path::PathBuf::from(home.trim()).join(".qioqio/credentials.toml");
        if !cred_candidates.contains(&dot_qio) {
            cred_candidates.push(dot_qio);
        }
    }
    for path in cred_candidates {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            for cred in parse_qioqio_credentials_toml(&raw) {
                if seen_ids.insert(cred.provider_id.clone()) {
                    found.push(cred);
                }
            }
        }
    }

    // 3. Local loopback model servers (Ollama / LM Studio)
    if probe_loopback_port(11434) && seen_ids.insert("local-ollama".to_owned()) {
        found.push(DetectedLocalCredential {
            provider_id: "local-ollama".to_owned(),
            display_name: "Local Ollama".to_owned(),
            base_url: "http://127.0.0.1:11434/v1".to_owned(),
            protocol: "openai-compat".to_owned(),
            local: true,
            source_label: "Local · 127.0.0.1:11434".to_owned(),
            masked_key: "No key required".to_owned(),
            api_key: None,
        });
    }
    if probe_loopback_port(1234) && seen_ids.insert("local-lmstudio".to_owned()) {
        found.push(DetectedLocalCredential {
            provider_id: "local-lmstudio".to_owned(),
            display_name: "LM Studio".to_owned(),
            base_url: "http://127.0.0.1:1234/v1".to_owned(),
            protocol: "openai-compat".to_owned(),
            local: true,
            source_label: "Local · 127.0.0.1:1234".to_owned(),
            masked_key: "No key required".to_owned(),
            api_key: None,
        });
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_qioqio_credentials_toml_imports_explicit_keys_and_skips_forbidden_refs() {
        let sample = r#"
[providers.openrouter]
api_key = "sk-or-v1-example-secret-1234"

[providers.anthropic]
external_ref = "claude:/home/user/.claude/credentials.json"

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
