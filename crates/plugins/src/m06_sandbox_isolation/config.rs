use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use qioqio_core::SandboxKind;
use qioqio_sandbox::SandboxMode;
use serde::{Deserialize, Serialize};

pub const PLUGIN_ID: &str = "m06_sandbox_isolation";

/// Behavior when the OS-level sandbox is unavailable in `guard` mode.
/// `Warn` (default) silently degrades to app-layer guards and marks the status;
/// `FailClosed` refuses to run unprotected (used by `strict_untrusted`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxFallbackPolicy {
    #[default]
    Warn,
    FailClosed,
}

/// Runtime-mutable sandbox state shared with the `/sandbox` hot-switch path and the HUD
/// badge. Mode changes take effect immediately without reprovisioning or LLM-prefix churn.
#[derive(Clone, Debug)]
pub struct SandboxRuntimeState {
    pub mode: SandboxMode,
    /// Extra writable/readable roots granted mid-session via HITL escalation or
    /// `/sandbox allow <path>`.
    pub session_allowed_paths: BTreeSet<PathBuf>,
    /// Cloud-metadata targets approved for the whole session (HITL "Allow for session").
    pub session_metadata_bypass: BTreeSet<String>,
    /// Live toggle for the cross-workspace write reminder (`/sandbox cross-warn`).
    pub cross_workspace_write_prompt: bool,
    /// Recorded backend reality after the last `before_agent`: `os` (kernel sandbox
    /// provisioned), `app-only` (degraded per `fallback_policy`), or `off`.
    pub backend: String,
    /// Last failure detail when degrading (`backend == "app-only"`).
    pub degrade_reason: Option<String>,
}

impl SandboxRuntimeState {
    pub fn new(mode: SandboxMode) -> Self {
        Self {
            mode,
            session_allowed_paths: BTreeSet::new(),
            session_metadata_bypass: BTreeSet::new(),
            cross_workspace_write_prompt: true,
            backend: if matches!(mode, SandboxMode::Off) {
                "off".to_owned()
            } else {
                "pending".to_owned()
            },
            degrade_reason: None,
        }
    }
}

/// Snapshot for `/sandbox` display and the HUD badge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxStatus {
    pub mode: SandboxMode,
    pub backend: String,
    pub session_allowed_paths: Vec<String>,
    pub degrade_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SandboxIsolationConfig {
    pub kind: SandboxKind,
    pub require_sandbox: bool,
    pub strict_kind_match: bool,
    pub writable_paths: Vec<PathBuf>,
    pub denied_paths: Vec<PathBuf>,
    /// App-layer HighRisk read/write targets (profile `safety.denied_paths`):
    /// `.env`, key material, credential stores. Kept separate from `denied_paths`,
    /// which in `guard` mode carries the OS deny-write blacklist.
    #[serde(default)]
    pub sensitive_read_paths: Vec<PathBuf>,
    /// Write-only protected injection points (HITL-escalated instead of silently
    /// allowed); reading them stays permitted. Empty in `strict_untrusted` semantics.
    #[serde(default)]
    pub protected_write_paths: Vec<PathBuf>,
    pub network_allowed: bool,
    pub docker_image: Option<String>,
    pub env_allowlist: Vec<String>,
    pub read_only_rootfs: bool,
    pub cpu_limit: Option<f32>,
    pub memory_limit_mb: Option<u64>,
    pub target_branch: String,
    pub auto_merge_on_success: bool,
    pub teardown_on_exit: bool,
    #[serde(default = "default_true")]
    pub teardown_on_drop: bool,
    /// Enforcement tier; defaults to the permissive `workspace_write` posture.
    #[serde(default)]
    pub mode: SandboxMode,
    /// Degrade behavior when the OS sandbox backend is unavailable.
    #[serde(default)]
    pub fallback_policy: SandboxFallbackPolicy,
    /// HITL escalation enabled (interactive chat path). Headless runs keep `false`
    /// so out-of-workspace writes get a deterministic deny instead of a hang.
    #[serde(default)]
    pub escalation_enabled: bool,
    /// `guard` mode: prompt once (default `Allow once`) when a structured write tool
    /// touches an ordinary host file outside the workspace. `false` silences the
    /// reminder entirely (HighRisk blacklist targets still escalate).
    #[serde(default = "default_true")]
    pub cross_workspace_write_prompt: bool,
}

fn default_true() -> bool {
    true
}

impl SandboxIsolationConfig {
    /// `true` when the mode keeps the denylist guard + HITL escalation UX.
    pub fn is_guard(&self) -> bool {
        matches!(self.mode, SandboxMode::Guard)
    }

    /// `true` when enforcement is fully inert.
    pub fn is_off(&self) -> bool {
        matches!(self.mode, SandboxMode::Off)
    }
}

impl Default for SandboxIsolationConfig {
    fn default() -> Self {
        Self {
            kind: SandboxKind::Local,
            require_sandbox: true,
            strict_kind_match: true,
            writable_paths: Vec::new(),
            denied_paths: vec![PathBuf::from(".env")],
            sensitive_read_paths: vec![PathBuf::from(".env")],
            protected_write_paths: Vec::new(),
            network_allowed: true,
            docker_image: None,
            env_allowlist: vec![
                "PATH".to_owned(),
                "HOME".to_owned(),
                "TERM".to_owned(),
                "LANG".to_owned(),
                "RUST_BACKTRACE".to_owned(),
            ],
            read_only_rootfs: false,
            cpu_limit: None,
            memory_limit_mb: None,
            target_branch: "main".to_owned(),
            auto_merge_on_success: true,
            teardown_on_exit: true,
            teardown_on_drop: true,
            mode: SandboxMode::Guard,
            fallback_policy: SandboxFallbackPolicy::Warn,
            escalation_enabled: false,
            cross_workspace_write_prompt: true,
        }
    }
}

/// Approval tier for an out-of-policy operation: `Standard` prompts once defaulting to
/// allow; `HighRisk` (credentials, persistence injection points, system dirs, cloud
/// metadata) renders a red alert, defaults to deny, and requires a second confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RiskTier {
    Standard,
    HighRisk,
}

/// Heuristic for credential-flavoured targets (drives the escalation wording).
pub(crate) fn credential_marker(target: &Path) -> bool {
    let lowered = target.to_string_lossy().to_ascii_lowercase();
    [".ssh", ".aws", ".gnupg", ".kube", "keychains", ".env", "credentials"]
        .iter()
        .any(|m| lowered.contains(m))
}

/// Convenience: resolves the home directory for path-list builders in tests and wiring.
pub fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|_| PathBuf::from("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_mode_parses_aliases_and_defaults_to_guard() {
        assert_eq!(SandboxMode::default(), SandboxMode::Guard);
        assert_eq!(SandboxMode::parse("guard"), Some(SandboxMode::Guard));
        assert_eq!(SandboxMode::parse("ws"), Some(SandboxMode::Guard));
        assert_eq!(
            SandboxMode::parse("strict"),
            Some(SandboxMode::StrictUntrusted)
        );
        assert_eq!(SandboxMode::parse("off"), Some(SandboxMode::Off));
        assert_eq!(SandboxMode::parse("bogus"), None);
        assert_eq!(
            serde_json::from_str::<SandboxMode>("\"workspace_write\"").unwrap(),
            SandboxMode::Guard,
            "legacy profile strings stay valid"
        );
    }

    #[test]
    fn default_config_is_guard_with_network_open_and_cross_prompt() {
        let cfg = SandboxIsolationConfig::default();
        assert!(cfg.is_guard());
        assert!(!cfg.is_off());
        assert!(cfg.network_allowed);
        assert_eq!(cfg.fallback_policy, SandboxFallbackPolicy::Warn);
        assert!(!cfg.escalation_enabled, "headless default stays deterministic");
        assert!(cfg.cross_workspace_write_prompt);
    }
}
