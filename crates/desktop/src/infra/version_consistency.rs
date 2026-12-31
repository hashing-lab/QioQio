//! Version-number-independent runtime build consistency checks & relaunch helpers across
//! `qioqio-desktop` (Desktop), `qioqio-harness` (CLI), and `qioqiod` (Daemon).
//!
//! Never relies on SemVer (`0.8.0`) or git commit history alone: compares deterministic scoped
//! source-tree SHA-256 fingerprints (`QIOQIO_*_SOURCE_FP`), build profiles (`debug`/`release`),
//! and executable content SHA-256 hashes captured once at startup.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::i18n::Locale;
use crate::infra::http_client::GatewayEndpointConfig;
use crate::infra::service::{
    discover_local_gateway_endpoint, find_qioqiod_bin, qioqio_home_dir,
};
use crate::state::live_turn::{enriched_gui_path, find_qioqio_harness_bin};

pub const DESKTOP_SOURCE_FP: &str = env!("QIOQIO_DESKTOP_SOURCE_FP");
pub const EXPECTED_CLI_SOURCE_FP: &str = env!("QIOQIO_EXPECTED_CLI_SOURCE_FP");
pub const EXPECTED_DAEMON_SOURCE_FP: &str = env!("QIOQIO_EXPECTED_DAEMON_SOURCE_FP");
pub const DESKTOP_BUILD_PROFILE: &str = env!("QIOQIO_BUILD_PROFILE");
pub const DESKTOP_BUILD_TIMESTAMP: &str = env!("QIOQIO_BUILD_TIMESTAMP");
pub const DESKTOP_GIT_SHA: &str = env!("QIOQIO_GIT_SHA");
pub const WORKSPACE_ROOT_HINT: &str = env!("QIOQIO_WORKSPACE_ROOT");

static RUNNING_DESKTOP_IDENTITY: OnceLock<Option<(PathBuf, String)>> = OnceLock::new();

/// Captures the executable path and instant metadata stamp (`dev/ino/len/mtime`) of the currently
/// executing `qioqio-desktop` binary once at boot (~0.01ms, zero file hashing) so later on-disk
/// recompilations are detected immediately even after Cargo unlinks/replaces the binary.
pub fn capture_running_desktop_binary_identity() -> Option<(PathBuf, String)> {
    RUNNING_DESKTOP_IDENTITY
        .get_or_init(|| {
            let path = std::env::current_exe().ok()?;
            let stamp = executable_file_stamp(&path)?;
            Some((path, stamp))
        })
        .clone()
}

/// Identifies one of the three co-operating QioQio runtime binaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeComponent {
    Desktop,
    Cli,
    Daemon,
}

impl RuntimeComponent {
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Cli => "CLI",
            Self::Daemon => "Daemon",
        }
    }

    #[must_use]
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Desktop => "qioqio-desktop",
            Self::Cli => "qioqio-harness",
            Self::Daemon => "qioqiod",
        }
    }
}

/// Consistency classification for a single runtime component.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentConsistencyStatus {
    /// Source fingerprint, build profile, and running binary digest all match.
    Consistent,
    /// Daemon is not currently running, and the on-disk daemon binary matches.
    NotRunning,
    /// On-disk binary already matches, but the live process in memory is an older build.
    StaleRunning,
    /// Active resolved binary is mismatched, while another local candidate (e.g. sibling) matches.
    PathConflict,
    /// On-disk binary was built from different source contents than Desktop expects.
    StaleBinary,
    /// Binary was built under a different Cargo profile (`debug` vs `release`).
    ProfileMismatch,
    /// Binary predates `build-info` / `sourceFingerprint` reporting.
    LegacyBuild,
    /// Binary could not be located on disk.
    Missing,
}

impl ComponentConsistencyStatus {
    #[must_use]
    pub const fn is_mismatch(self) -> bool {
        !matches!(self, Self::Consistent | Self::NotRunning)
    }

    #[must_use]
    pub const fn label(self, locale: Locale) -> &'static str {
        match (locale, self) {
            (Locale::ZhCn, Self::Consistent) => "正常",
            (Locale::EnUs, Self::Consistent) => "Up to date",
            (Locale::ZhCn, Self::NotRunning) => "未运行",
            (Locale::EnUs, Self::NotRunning) => "Stopped",
            (Locale::ZhCn, Self::StaleRunning) => "需重启",
            (Locale::EnUs, Self::StaleRunning) => "Restart needed",
            (Locale::ZhCn, Self::PathConflict) => "路径冲突",
            (Locale::EnUs, Self::PathConflict) => "Path mismatch",
            (Locale::ZhCn, Self::StaleBinary) => "需更新",
            (Locale::EnUs, Self::StaleBinary) => "Outdated",
            (Locale::ZhCn, Self::ProfileMismatch) => "构建不匹配",
            (Locale::EnUs, Self::ProfileMismatch) => "Profile mismatch",
            (Locale::ZhCn, Self::LegacyBuild) => "版本过旧",
            (Locale::EnUs, Self::LegacyBuild) => "Legacy",
            (Locale::ZhCn, Self::Missing) => "未找到",
            (Locale::EnUs, Self::Missing) => "Missing",
        }
    }
}

/// Observed consistency result for one binary (`Desktop`, `CLI`, or `Daemon`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentIdentityCheck {
    pub component: RuntimeComponent,
    pub status: ComponentConsistencyStatus,
    pub expected_fp: String,
    pub actual_fp: Option<String>,
    pub expected_profile: String,
    pub actual_profile: Option<String>,
    pub running_pid: Option<u32>,
    pub binary_path: Option<PathBuf>,
    pub suggested_binary_path: Option<PathBuf>,
    pub detail: String,
}

impl ComponentIdentityCheck {
    #[must_use]
    pub fn short_expected_fp(&self) -> &str {
        short_fp(&self.expected_fp)
    }

    #[must_use]
    pub fn short_actual_fp(&self) -> Option<&str> {
        self.actual_fp.as_deref().map(short_fp)
    }
}

/// Aggregated consistency snapshot across Desktop, CLI, and Daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeConsistencyReport {
    pub checked_at: String,
    pub workspace_root: Option<PathBuf>,
    pub desktop: ComponentIdentityCheck,
    pub cli: ComponentIdentityCheck,
    pub daemon: ComponentIdentityCheck,
}

impl RuntimeConsistencyReport {
    #[must_use]
    pub fn all_checks(&self) -> [&ComponentIdentityCheck; 3] {
        [&self.desktop, &self.cli, &self.daemon]
    }

    #[must_use]
    pub fn has_mismatch(&self) -> bool {
        self.all_checks().iter().any(|c| c.status.is_mismatch())
    }

    #[must_use]
    pub fn mismatched_components(&self) -> Vec<RuntimeComponent> {
        self.all_checks()
            .into_iter()
            .filter(|c| c.status.is_mismatch())
            .map(|c| c.component)
            .collect()
    }

    /// Stable signature of the current mismatch state so a user dismissal stays dismissed until
    /// the actual mismatch changes.
    #[must_use]
    pub fn mismatch_signature(&self) -> String {
        format!(
            "d:{:?}:{:?}|c:{:?}:{:?}|g:{:?}:{:?}",
            self.desktop.status,
            self.desktop.actual_fp,
            self.cli.status,
            self.cli.actual_fp,
            self.daemon.status,
            self.daemon.actual_fp,
        )
    }

    /// Cargo packages that must be rebuilt in a local workspace before relaunching.
    #[must_use]
    pub fn workspace_packages_to_rebuild(&self) -> Vec<String> {
        if self.workspace_root.is_none() {
            return Vec::new();
        }
        let mut pkgs = Vec::new();
        if matches!(
            self.cli.status,
            ComponentConsistencyStatus::StaleBinary
                | ComponentConsistencyStatus::ProfileMismatch
                | ComponentConsistencyStatus::LegacyBuild
                | ComponentConsistencyStatus::Missing
        ) {
            pkgs.push("qioqio-cli".to_owned());
        }
        if matches!(
            self.daemon.status,
            ComponentConsistencyStatus::StaleBinary
                | ComponentConsistencyStatus::ProfileMismatch
                | ComponentConsistencyStatus::LegacyBuild
                | ComponentConsistencyStatus::Missing
        ) {
            pkgs.push("qioqiod".to_owned());
        }
        pkgs
    }

    /// Matching CLI binary path to switch to immediately when a `PathConflict` exists.
    #[must_use]
    pub fn matching_cli_switch_path(&self) -> Option<PathBuf> {
        (self.cli.status == ComponentConsistencyStatus::PathConflict)
            .then(|| self.cli.suggested_binary_path.clone())
            .flatten()
    }

    /// Whether Daemon needs a restart/relaunch (either directly using an already-matching binary
    /// or after rebuilding in the workspace).
    #[must_use]
    pub fn needs_daemon_relaunch(&self) -> bool {
        matches!(
            self.daemon.status,
            ComponentConsistencyStatus::StaleRunning
                | ComponentConsistencyStatus::PathConflict
                | ComponentConsistencyStatus::StaleBinary
                | ComponentConsistencyStatus::ProfileMismatch
                | ComponentConsistencyStatus::LegacyBuild
        ) && (self.daemon.running_pid.is_some()
            || self.daemon.suggested_binary_path.is_some()
            || self.workspace_root.is_some())
    }

    /// Updated on-disk Desktop binary path when the running Desktop process itself is stale.
    #[must_use]
    pub fn desktop_relaunch_path(&self) -> Option<PathBuf> {
        (self.desktop.status == ComponentConsistencyStatus::StaleRunning)
            .then(|| {
                self.desktop
                    .suggested_binary_path
                    .clone()
                    .or_else(|| self.desktop.binary_path.clone())
            })
            .flatten()
    }

    #[must_use]
    pub fn has_automatic_action(&self) -> bool {
        !self.workspace_packages_to_rebuild().is_empty()
            || self.matching_cli_switch_path().is_some()
            || self.needs_daemon_relaunch()
            || self.desktop_relaunch_path().is_some()
    }

    /// Returns `true` when mismatched component(s) (`CLI` / `Daemon`) can be silently synchronized
    /// in the background without closing or interrupting the running Desktop window.
    #[must_use]
    pub fn can_silent_auto_upgrade(&self) -> bool {
        if !self.has_mismatch() {
            return false;
        }
        if self.desktop.status.is_mismatch() || self.desktop_relaunch_path().is_some() {
            return false;
        }
        self.matching_cli_switch_path().is_some()
            || !self.workspace_packages_to_rebuild().is_empty()
            || self.needs_daemon_relaunch()
    }

    #[must_use]
    pub fn primary_action_label(&self, locale: Locale) -> &'static str {
        let needs_rebuild = !self.workspace_packages_to_rebuild().is_empty();
        let needs_relaunch = self.needs_daemon_relaunch() || self.desktop_relaunch_path().is_some();
        match (locale, needs_rebuild, needs_relaunch) {
            (Locale::ZhCn, true, true) => "重编并重新拉起",
            (Locale::EnUs, true, true) => "Rebuild & Relaunch",
            (Locale::ZhCn, true, false) => "重编匹配版本",
            (Locale::EnUs, true, false) => "Rebuild Matching Build",
            (Locale::ZhCn, false, true) => "重新拉起",
            (Locale::EnUs, false, true) => "Relaunch Correct Version",
            (Locale::ZhCn, false, false) => "切换至正确版本",
            (Locale::EnUs, false, false) => "Use Matching Version",
        }
    }

    #[must_use]
    pub fn headline(&self, locale: Locale) -> String {
        let names: Vec<&str> = self
            .mismatched_components()
            .into_iter()
            .map(RuntimeComponent::display_name)
            .collect();
        let joined = names.join(" / ");
        match locale {
            Locale::ZhCn => format!("检测到组件版本不一致（{joined}），是否重新拉起并使用正确版本？"),
            Locale::EnUs => format!(
                "Build mismatch detected ({joined}) — relaunch with matching version?"
            ),
        }
    }
}

/// Raw probe payload returned by `qioqio-harness build-info --json` or `qioqiod info --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbedBinaryIdentity {
    pub path: PathBuf,
    pub source_fingerprint: Option<String>,
    pub build_profile: Option<String>,
    pub build_timestamp: Option<u64>,
    pub binary_sha256: Option<String>,
    /// True when the binary executed but failed to recognize `build-info` / `info --json`.
    pub legacy_unsupported: bool,
}

/// Raw probe payload returned by live `GET /api/health` on `qioqiod`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbedRunningDaemon {
    pub pid: Option<u32>,
    pub source_fingerprint: Option<String>,
    pub build_profile: Option<String>,
    pub build_timestamp: Option<u64>,
    pub binary_sha256: Option<String>,
}

/// Pure observation struct passed to [`evaluate_runtime_consistency`] (fully unit-testable).
#[derive(Clone, Debug)]
pub struct ConsistencyObservation {
    pub checked_at: String,
    pub expected_profile: String,
    pub desktop_source_fp: String,
    pub expected_cli_fp: String,
    pub expected_daemon_fp: String,
    pub workspace_root: Option<PathBuf>,
    pub desktop_exe_path: Option<PathBuf>,
    pub running_desktop_sha256: Option<String>,
    pub on_disk_desktop_sha256: Option<String>,
    pub active_cli: Option<ProbedBinaryIdentity>,
    pub sibling_cli: Option<ProbedBinaryIdentity>,
    pub running_daemon: Option<ProbedRunningDaemon>,
    pub on_disk_daemon: Option<ProbedBinaryIdentity>,
}

/// Pure decision engine evaluating Desktop, CLI, and Daemon build consistency without I/O.
#[must_use]
pub fn evaluate_runtime_consistency(obs: ConsistencyObservation) -> RuntimeConsistencyReport {
    // 1. Desktop: detect if on-disk executable was rebuilt after this process started.
    let desktop_stale = match (&obs.running_desktop_sha256, &obs.on_disk_desktop_sha256) {
        (Some(run), Some(disk)) => run != disk,
        _ => false,
    };
    let desktop = ComponentIdentityCheck {
        component: RuntimeComponent::Desktop,
        status: if desktop_stale {
            ComponentConsistencyStatus::StaleRunning
        } else {
            ComponentConsistencyStatus::Consistent
        },
        expected_fp: obs.desktop_source_fp.clone(),
        actual_fp: Some(obs.desktop_source_fp.clone()),
        expected_profile: obs.expected_profile.clone(),
        actual_profile: Some(obs.expected_profile.clone()),
        running_pid: Some(std::process::id()),
        binary_path: obs.desktop_exe_path.clone(),
        suggested_binary_path: desktop_stale.then(|| obs.desktop_exe_path.clone()).flatten(),
        detail: if desktop_stale {
            "On-disk qioqio-desktop binary changed since launch; relaunch to run the new build."
                .to_owned()
        } else {
            format!(
                "fp {} ({})",
                short_fp(&obs.desktop_source_fp),
                obs.expected_profile
            )
        },
    };

    // 2. CLI (`qioqio-harness`): compare source fingerprint + build profile; detect shadowed sibling.
    let cli = evaluate_cli_check(
        &obs.expected_cli_fp,
        &obs.expected_profile,
        obs.active_cli.as_ref(),
        obs.sibling_cli.as_ref(),
    );

    // 3. Daemon (`qioqiod`): compare live running `/api/health` AND on-disk `qioqiod info --json`.
    let daemon = evaluate_daemon_check(
        &obs.expected_daemon_fp,
        &obs.expected_profile,
        obs.running_daemon.as_ref(),
        obs.on_disk_daemon.as_ref(),
    );

    RuntimeConsistencyReport {
        checked_at: obs.checked_at,
        workspace_root: obs.workspace_root,
        desktop,
        cli,
        daemon,
    }
}

fn identity_matches(id: &ProbedBinaryIdentity, expected_fp: &str, expected_profile: &str) -> bool {
    !id.legacy_unsupported
        && id.source_fingerprint.as_deref() == Some(expected_fp)
        && id.build_profile.as_deref() == Some(expected_profile)
}

fn evaluate_cli_check(
    expected_fp: &str,
    expected_profile: &str,
    active: Option<&ProbedBinaryIdentity>,
    sibling: Option<&ProbedBinaryIdentity>,
) -> ComponentIdentityCheck {
    let Some(act) = active else {
        return ComponentIdentityCheck {
            component: RuntimeComponent::Cli,
            status: ComponentConsistencyStatus::Missing,
            expected_fp: expected_fp.to_owned(),
            actual_fp: None,
            expected_profile: expected_profile.to_owned(),
            actual_profile: None,
            running_pid: None,
            binary_path: None,
            suggested_binary_path: sibling
                .filter(|s| identity_matches(s, expected_fp, expected_profile))
                .map(|s| s.path.clone()),
            detail: "qioqio-harness binary not found next to desktop or on PATH.".to_owned(),
        };
    };

    if identity_matches(act, expected_fp, expected_profile) {
        return ComponentIdentityCheck {
            component: RuntimeComponent::Cli,
            status: ComponentConsistencyStatus::Consistent,
            expected_fp: expected_fp.to_owned(),
            actual_fp: act.source_fingerprint.clone(),
            expected_profile: expected_profile.to_owned(),
            actual_profile: act.build_profile.clone(),
            running_pid: None,
            binary_path: Some(act.path.clone()),
            suggested_binary_path: None,
            detail: format!("fp {} ({expected_profile})", short_fp(expected_fp)),
        };
    }

    if let Some(sib) = sibling
        && sib.path != act.path
        && identity_matches(sib, expected_fp, expected_profile)
    {
        return ComponentIdentityCheck {
            component: RuntimeComponent::Cli,
            status: ComponentConsistencyStatus::PathConflict,
            expected_fp: expected_fp.to_owned(),
            actual_fp: act.source_fingerprint.clone(),
            expected_profile: expected_profile.to_owned(),
            actual_profile: act.build_profile.clone(),
            running_pid: None,
            binary_path: Some(act.path.clone()),
            suggested_binary_path: Some(sib.path.clone()),
            detail: format!(
                "Active CLI {} is out of sync, while sibling {} matches fp {}.",
                act.path.display(),
                sib.path.display(),
                short_fp(expected_fp),
            ),
        };
    }

    let (status, detail) = if act.legacy_unsupported || act.source_fingerprint.is_none() {
        (
            ComponentConsistencyStatus::LegacyBuild,
            format!(
                "{} is an older build lacking `build-info` (expected fp {}).",
                act.path.display(),
                short_fp(expected_fp),
            ),
        )
    } else if act.source_fingerprint.as_deref() == Some(expected_fp)
        && act.build_profile.as_deref() != Some(expected_profile)
    {
        (
            ComponentConsistencyStatus::ProfileMismatch,
            format!(
                "CLI profile '{}' differs from Desktop '{expected_profile}'.",
                act.build_profile.as_deref().unwrap_or("unknown"),
            ),
        )
    } else {
        (
            ComponentConsistencyStatus::StaleBinary,
            format!(
                "CLI fp {} != expected {}.",
                act.source_fingerprint
                    .as_deref()
                    .map_or("unknown", short_fp),
                short_fp(expected_fp),
            ),
        )
    };

    ComponentIdentityCheck {
        component: RuntimeComponent::Cli,
        status,
        expected_fp: expected_fp.to_owned(),
        actual_fp: act.source_fingerprint.clone(),
        expected_profile: expected_profile.to_owned(),
        actual_profile: act.build_profile.clone(),
        running_pid: None,
        binary_path: Some(act.path.clone()),
        suggested_binary_path: None,
        detail,
    }
}

fn evaluate_daemon_check(
    expected_fp: &str,
    expected_profile: &str,
    running: Option<&ProbedRunningDaemon>,
    on_disk: Option<&ProbedBinaryIdentity>,
) -> ComponentIdentityCheck {
    let disk_matches = on_disk.is_some_and(|d| identity_matches(d, expected_fp, expected_profile));
    let disk_path = on_disk.map(|d| d.path.clone());

    if let Some(live) = running {
        let live_fp_matches = live.source_fingerprint.as_deref() == Some(expected_fp);
        let live_profile_matches = live.build_profile.as_deref() == Some(expected_profile);
        let live_sha_differs_from_matching_disk = disk_matches
            && match (
                live.binary_sha256.as_deref(),
                on_disk.and_then(|d| d.binary_sha256.as_deref()),
            ) {
                (Some(run_sha), Some(disk_sha)) => run_sha != disk_sha,
                _ => false,
            };
        let live_build_ts_differs_from_matching_disk = disk_matches
            && match (
                live.build_timestamp,
                on_disk.and_then(|d| d.build_timestamp),
            ) {
                (Some(run_ts), Some(disk_ts)) if run_ts > 0 && disk_ts > 0 => run_ts != disk_ts,
                _ => false,
            };

        if live_fp_matches
            && live_profile_matches
            && !live_sha_differs_from_matching_disk
            && !live_build_ts_differs_from_matching_disk
        {
            return ComponentIdentityCheck {
                component: RuntimeComponent::Daemon,
                status: ComponentConsistencyStatus::Consistent,
                expected_fp: expected_fp.to_owned(),
                actual_fp: live.source_fingerprint.clone(),
                expected_profile: expected_profile.to_owned(),
                actual_profile: live.build_profile.clone(),
                running_pid: live.pid,
                binary_path: disk_path,
                suggested_binary_path: None,
                detail: format!("fp {} ({expected_profile})", short_fp(expected_fp)),
            };
        }

        if disk_matches {
            let reason = if live.source_fingerprint.is_none() {
                "Running qioqiod is an older process lacking source fingerprint; matching binary is ready on disk."
                    .to_owned()
            } else if !live_fp_matches {
                format!(
                    "Running qioqiod fp {} != expected {}; matching binary is ready on disk.",
                    live.source_fingerprint
                        .as_deref()
                        .map_or("unknown", short_fp),
                    short_fp(expected_fp),
                )
            } else if !live_profile_matches {
                format!(
                    "Running qioqiod profile '{}' != '{expected_profile}'; matching binary is ready on disk.",
                    live.build_profile.as_deref().unwrap_or("unknown"),
                )
            } else {
                "On-disk qioqiod binary was rebuilt after the running daemon started.".to_owned()
            };
            return ComponentIdentityCheck {
                component: RuntimeComponent::Daemon,
                status: ComponentConsistencyStatus::StaleRunning,
                expected_fp: expected_fp.to_owned(),
                actual_fp: live.source_fingerprint.clone(),
                expected_profile: expected_profile.to_owned(),
                actual_profile: live.build_profile.clone(),
                running_pid: live.pid,
                binary_path: disk_path.clone(),
                suggested_binary_path: disk_path,
                detail: reason,
            };
        }

        let (status, detail) = if live.source_fingerprint.is_none()
            && on_disk.is_none_or(|d| d.legacy_unsupported || d.source_fingerprint.is_none())
        {
            (
                ComponentConsistencyStatus::LegacyBuild,
                format!(
                    "Running & on-disk qioqiod lack build fingerprint (expected fp {}).",
                    short_fp(expected_fp),
                ),
            )
        } else if live_fp_matches && !live_profile_matches {
            (
                ComponentConsistencyStatus::ProfileMismatch,
                format!(
                    "Daemon profile '{}' differs from Desktop '{expected_profile}'.",
                    live.build_profile.as_deref().unwrap_or("unknown"),
                ),
            )
        } else {
            (
                ComponentConsistencyStatus::StaleBinary,
                format!(
                    "Daemon fp {} != expected {}.",
                    live.source_fingerprint
                        .as_deref()
                        .or_else(|| on_disk.and_then(|d| d.source_fingerprint.as_deref()))
                        .map_or("unknown", short_fp),
                    short_fp(expected_fp),
                ),
            )
        };
        return ComponentIdentityCheck {
            component: RuntimeComponent::Daemon,
            status,
            expected_fp: expected_fp.to_owned(),
            actual_fp: live
                .source_fingerprint
                .clone()
                .or_else(|| on_disk.and_then(|d| d.source_fingerprint.clone())),
            expected_profile: expected_profile.to_owned(),
            actual_profile: live
                .build_profile
                .clone()
                .or_else(|| on_disk.and_then(|d| d.build_profile.clone())),
            running_pid: live.pid,
            binary_path: disk_path,
            suggested_binary_path: None,
            detail,
        };
    }

    // Daemon not currently running — inspect on-disk binary.
    match on_disk {
        None => ComponentIdentityCheck {
            component: RuntimeComponent::Daemon,
            status: ComponentConsistencyStatus::Missing,
            expected_fp: expected_fp.to_owned(),
            actual_fp: None,
            expected_profile: expected_profile.to_owned(),
            actual_profile: None,
            running_pid: None,
            binary_path: None,
            suggested_binary_path: None,
            detail: "qioqiod binary not found next to desktop or on PATH.".to_owned(),
        },
        Some(disk) if disk_matches => ComponentIdentityCheck {
            component: RuntimeComponent::Daemon,
            status: ComponentConsistencyStatus::NotRunning,
            expected_fp: expected_fp.to_owned(),
            actual_fp: disk.source_fingerprint.clone(),
            expected_profile: expected_profile.to_owned(),
            actual_profile: disk.build_profile.clone(),
            running_pid: None,
            binary_path: Some(disk.path.clone()),
            suggested_binary_path: None,
            detail: format!("Not running; on-disk binary matches fp {}.", short_fp(expected_fp)),
        },
        Some(disk) => {
            let status = if disk.legacy_unsupported || disk.source_fingerprint.is_none() {
                ComponentConsistencyStatus::LegacyBuild
            } else if disk.source_fingerprint.as_deref() == Some(expected_fp)
                && disk.build_profile.as_deref() != Some(expected_profile)
            {
                ComponentConsistencyStatus::ProfileMismatch
            } else {
                ComponentConsistencyStatus::StaleBinary
            };
            ComponentIdentityCheck {
                component: RuntimeComponent::Daemon,
                status,
                expected_fp: expected_fp.to_owned(),
                actual_fp: disk.source_fingerprint.clone(),
                expected_profile: expected_profile.to_owned(),
                actual_profile: disk.build_profile.clone(),
                running_pid: None,
                binary_path: Some(disk.path.clone()),
                suggested_binary_path: None,
                detail: format!(
                    "On-disk qioqiod fp {} != expected {}.",
                    disk.source_fingerprint
                        .as_deref()
                        .map_or("unknown", short_fp),
                    short_fp(expected_fp),
                ),
            }
        }
    }
}

/// Runs a full live consistency check off the UI thread across Desktop, CLI, and Daemon.
///
/// Uses instant metadata stamps + compile-time source fingerprints and runs the CLI, on-disk
/// Daemon, and live `/api/health` probes concurrently so startup verification finishes in ~15ms.
#[must_use]
pub fn probe_runtime_consistency_blocking(
    configured_endpoint: Option<GatewayEndpointConfig>,
    cli_override: Option<PathBuf>,
) -> RuntimeConsistencyReport {
    let checked_at = chrono::Local::now().format("%H:%M:%S").to_string();
    let boot_desktop = capture_running_desktop_binary_identity();
    let desktop_exe = boot_desktop
        .as_ref()
        .map(|(p, _)| p.clone())
        .or_else(|| std::env::current_exe().ok());
    let running_desktop_sha256 = boot_desktop.map(|(_, stamp)| stamp);
    let on_disk_desktop_sha256 = desktop_exe.as_deref().and_then(executable_file_stamp);
    let workspace_root = detect_local_cargo_workspace();

    let active_cli_path = cli_override
        .filter(|p| p.is_file())
        .or_else(find_qioqio_harness_bin);
    let sibling_cli_path = desktop_exe
        .as_deref()
        .and_then(Path::parent)
        .map(|d| d.join("qioqio-harness"))
        .filter(|p| p.is_file());
    let distinct_sibling_cli_path = match (&active_cli_path, &sibling_cli_path) {
        (Some(a), Some(s)) if a == s => None,
        (_, Some(s)) => Some(s.clone()),
        _ => None,
    };

    let endpoint = configured_endpoint.or_else(discover_local_gateway_endpoint);
    let on_disk_daemon_path = find_qioqiod_bin();

    let (active_cli, distinct_sibling_cli, running_daemon, on_disk_daemon) =
        std::thread::scope(|scope| {
            let cli_handle = scope.spawn(|| {
                active_cli_path
                    .as_deref()
                    .map(probe_cli_binary_identity)
            });
            let sibling_handle = scope.spawn(|| {
                distinct_sibling_cli_path
                    .as_deref()
                    .map(probe_cli_binary_identity)
            });
            let live_daemon_handle = scope.spawn(|| {
                endpoint
                    .as_ref()
                    .and_then(|ep| probe_running_daemon_health(&ep.base_url))
            });
            let disk_daemon_handle = scope.spawn(|| {
                on_disk_daemon_path
                    .as_deref()
                    .map(probe_daemon_binary_identity)
            });
            (
                cli_handle.join().ok().flatten(),
                sibling_handle.join().ok().flatten(),
                live_daemon_handle.join().ok().flatten(),
                disk_daemon_handle.join().ok().flatten(),
            )
        });

    let sibling_cli = match (&active_cli_path, &sibling_cli_path) {
        (Some(a), Some(s)) if a == s => active_cli.clone(),
        _ => distinct_sibling_cli,
    };

    evaluate_runtime_consistency(ConsistencyObservation {
        checked_at,
        expected_profile: DESKTOP_BUILD_PROFILE.to_owned(),
        desktop_source_fp: DESKTOP_SOURCE_FP.to_owned(),
        expected_cli_fp: EXPECTED_CLI_SOURCE_FP.to_owned(),
        expected_daemon_fp: EXPECTED_DAEMON_SOURCE_FP.to_owned(),
        workspace_root,
        desktop_exe_path: desktop_exe,
        running_desktop_sha256,
        on_disk_desktop_sha256,
        active_cli,
        sibling_cli,
        running_daemon,
        on_disk_daemon,
    })
}

fn detect_local_cargo_workspace() -> Option<PathBuf> {
    let hint = PathBuf::from(WORKSPACE_ROOT_HINT);
    if hint.join("Cargo.toml").is_file()
        && hint.join("crates/cli/Cargo.toml").is_file()
        && hint.join("crates/qioqiod/Cargo.toml").is_file()
    {
        return Some(hint);
    }
    None
}

fn probe_cli_binary_identity(path: &Path) -> ProbedBinaryIdentity {
    let out = Command::new(path)
        .args(["build-info", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            if let Ok(val) = serde_json::from_slice::<Value>(&o.stdout) {
                return ProbedBinaryIdentity {
                    path: path.to_path_buf(),
                    source_fingerprint: val
                        .get("source_fingerprint")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    build_profile: val
                        .get("build_profile")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    build_timestamp: val.get("build_timestamp").and_then(Value::as_u64),
                    binary_sha256: val
                        .get("binary_stamp")
                        .or_else(|| val.get("binary_sha256"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    legacy_unsupported: false,
                };
            }
            ProbedBinaryIdentity {
                path: path.to_path_buf(),
                source_fingerprint: None,
                build_profile: None,
                build_timestamp: None,
                binary_sha256: None,
                legacy_unsupported: true,
            }
        }
        _ => ProbedBinaryIdentity {
            path: path.to_path_buf(),
            source_fingerprint: None,
            build_profile: None,
            build_timestamp: None,
            binary_sha256: None,
            legacy_unsupported: true,
        },
    }
}

fn probe_daemon_binary_identity(path: &Path) -> ProbedBinaryIdentity {
    let out = Command::new(path)
        .args(["info", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            if let Ok(val) = serde_json::from_slice::<Value>(&o.stdout) {
                return ProbedBinaryIdentity {
                    path: path.to_path_buf(),
                    source_fingerprint: val
                        .get("source_fingerprint")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    build_profile: val
                        .get("build_profile")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    build_timestamp: val.get("build_timestamp").and_then(Value::as_u64),
                    binary_sha256: val
                        .get("binary_stamp")
                        .or_else(|| val.get("binary_sha256"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    legacy_unsupported: false,
                };
            }
            ProbedBinaryIdentity {
                path: path.to_path_buf(),
                source_fingerprint: None,
                build_profile: None,
                build_timestamp: None,
                binary_sha256: None,
                legacy_unsupported: true,
            }
        }
        _ => ProbedBinaryIdentity {
            path: path.to_path_buf(),
            source_fingerprint: None,
            build_profile: None,
            build_timestamp: None,
            binary_sha256: None,
            legacy_unsupported: true,
        },
    }
}

fn parse_loopback_host_port(base_url: &str) -> Option<(String, u16)> {
    let stripped = base_url
        .trim()
        .strip_prefix("http://")
        .or_else(|| base_url.trim().strip_prefix("https://"))?;
    let authority = stripped.split('/').next()?;
    let (host, port_str) = authority.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;
    if matches!(host, "127.0.0.1" | "localhost") {
        Some((host.to_owned(), port))
    } else {
        None
    }
}

fn loopback_http_request(
    port: u16,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    timeout: Duration,
) -> Option<(u16, Vec<u8>)> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if let Some(tok) = bearer.filter(|t| !t.trim().is_empty()) {
        req.push_str(&format!("Authorization: Bearer {}\r\n", tok.trim()));
    }
    if method == "POST" {
        req.push_str("Content-Length: 0\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    let mut resp = Vec::new();
    let _ = stream.take(128 * 1024).read_to_end(&mut resp);
    let header_end = resp.windows(4).position(|w| w == b"\r\n\r\n")?;
    let status_line = std::str::from_utf8(&resp[..header_end]).ok()?.lines().next()?;
    let code = status_line.split_whitespace().nth(1)?.parse::<u16>().ok()?;
    Some((code, resp[header_end + 4..].to_vec()))
}

fn probe_running_daemon_health(base_url: &str) -> Option<ProbedRunningDaemon> {
    let (_, port) = parse_loopback_host_port(base_url)?;
    let (code, body) = loopback_http_request(port, "GET", "/api/health", None, Duration::from_millis(450))?;
    if !(200..300).contains(&code) {
        return None;
    }
    let val: Value = serde_json::from_slice(&body).ok()?;
    let pid = val.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok());
    let daemon = val.get("daemon");
    Some(ProbedRunningDaemon {
        pid,
        source_fingerprint: daemon
            .and_then(|d| d.get("sourceFingerprint"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        build_profile: daemon
            .and_then(|d| d.get("buildProfile"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        build_timestamp: daemon
            .and_then(|d| d.get("buildTimestamp"))
            .and_then(Value::as_u64),
        binary_sha256: daemon
            .and_then(|d| d.get("binarySha256"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

/// Gracefully stops any stale running local `qioqiod` (`POST /api/shutdown`, with verified-PID
/// `SIGTERM` fallback for older pre-fix `qioqiod` builds) and spawns `target_bin serve --mode unified`.
pub fn relaunch_local_qioqiod_blocking(
    target_bin: &Path,
    existing_ep: Option<&GatewayEndpointConfig>,
    existing_pid: Option<u32>,
) -> Result<String, String> {
    if !target_bin.is_file() {
        return Err(format!("Target qioqiod binary not found: {}", target_bin.display()));
    }
    let ep = existing_ep.cloned().or_else(discover_local_gateway_endpoint);
    let mut old_pid = existing_pid;

    if let Some(ref endpoint) = ep
        && let Some((_, port)) = parse_loopback_host_port(&endpoint.base_url)
    {
        if old_pid.is_none() {
            old_pid = probe_running_daemon_health(&endpoint.base_url).and_then(|d| d.pid);
        }
        let _ = loopback_http_request(
            port,
            "POST",
            "/api/shutdown",
            endpoint.bearer_token.as_deref(),
            Duration::from_millis(800),
        );
        let deadline = Instant::now() + Duration::from_millis(2_500);
        while Instant::now() < deadline {
            let health_gone = probe_running_daemon_health(&endpoint.base_url).is_none();
            let pid_gone = old_pid.is_none_or(|pid| !is_qioqiod_pid_alive(pid));
            if health_gone && pid_gone {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    // If `/health` timed out (e.g. wedged HTTP listener holding `daemon.lock`), recover the
    // holder PID directly from `runtime/router/state/daemon.lock` so restart can clear the lock.
    if old_pid.is_none() {
        old_pid = read_daemon_lock_pid();
    }

    // Fallback for older or wedged qioqiod processes that did not exit cleanly after `/api/shutdown`.
    if let Some(pid) = old_pid
        && is_qioqiod_pid_alive(pid)
    {
        terminate_verified_qioqiod_pid(pid);
        let deadline = Instant::now() + Duration::from_millis(2_000);
        while Instant::now() < deadline && is_qioqiod_pid_alive(pid) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if is_qioqiod_pid_alive(pid) {
            force_kill_verified_qioqiod_pid(pid);
            let kill_deadline = Instant::now() + Duration::from_millis(1_000);
            while Instant::now() < kill_deadline && is_qioqiod_pid_alive(pid) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    let log_dir = qioqio_home_dir().join("logs");
    let _ = std::fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("qioqiod.log");
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();

    let mut cmd = Command::new(target_bin);
    cmd.env("PATH", enriched_gui_path())
        .args(["serve", "--mode", "unified"])
        .stdin(Stdio::null());
    if let Some(f) = log_file {
        if let Ok(f_err) = f.try_clone() {
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(f_err));
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed spawning {}: {e}", target_bin.display()))?;
    let new_pid = child.id();

    let ready_deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < ready_deadline {
        std::thread::sleep(Duration::from_millis(120));
        if let Some(new_ep) = discover_local_gateway_endpoint()
            && let Some(live) = probe_running_daemon_health(&new_ep.base_url)
        {
            return Ok(format!(
                "Relaunched qioqiod (pid {}) from {}",
                live.pid.unwrap_or(new_pid),
                target_bin.display(),
            ));
        }
    }

    Ok(format!(
        "Spawned qioqiod (pid {new_pid}) from {}; waiting for health endpoint.",
        target_bin.display()
    ))
}

#[cfg(unix)]
fn is_qioqiod_pid_alive(pid: u32) -> bool {
    let Ok(out) = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let comm = String::from_utf8_lossy(&out.stdout).trim().to_ascii_lowercase();
    !comm.is_empty() && comm.contains("qioqio")
}

#[cfg(not(unix))]
fn is_qioqiod_pid_alive(_pid: u32) -> bool {
    false
}

fn parse_daemon_lock_pid(content: &str) -> Option<u32> {
    content.lines().find_map(|line| {
        line.trim()
            .strip_prefix("pid ")
            .and_then(|rest| rest.trim().parse::<u32>().ok())
            .filter(|&pid| pid > 0)
    })
}

fn read_daemon_lock_pid() -> Option<u32> {
    let mut candidates = vec![
        qioqio_home_dir()
            .join("runtime")
            .join("router")
            .join("state")
            .join("daemon.lock"),
    ];
    if let Ok(app_support) = std::env::var("QIOQIO_APP_SUPPORT")
        && !app_support.trim().is_empty()
    {
        candidates.push(
            PathBuf::from(app_support.trim())
                .join("runtime")
                .join("router")
                .join("state")
                .join("daemon.lock"),
        );
    }
    candidates.into_iter().find_map(|path| {
        let content = std::fs::read_to_string(path).ok()?;
        parse_daemon_lock_pid(&content)
    })
}

#[cfg(unix)]
fn terminate_verified_qioqiod_pid(pid: u32) {
    if is_qioqiod_pid_alive(pid) {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(unix))]
fn terminate_verified_qioqiod_pid(_pid: u32) {}

#[cfg(unix)]
fn force_kill_verified_qioqiod_pid(pid: u32) {
    if is_qioqiod_pid_alive(pid) {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(unix))]
fn force_kill_verified_qioqiod_pid(_pid: u32) {}

/// Rebuilds the specified workspace packages (`qioqio-cli` and/or `qioqiod`) under the profile
/// matching the running Desktop build so on-disk binaries come back into lockstep.
pub fn rebuild_workspace_packages_blocking(
    workspace_root: &Path,
    packages: &[String],
    release: bool,
) -> Result<String, String> {
    if packages.is_empty() {
        return Ok("No workspace packages needed rebuild.".to_owned());
    }
    let mut cmd = Command::new("cargo");
    cmd.current_dir(workspace_root)
        .env("PATH", enriched_gui_path())
        .arg("build")
        .arg("--locked");
    if release {
        cmd.arg("--release");
    }
    for pkg in packages {
        cmd.arg("-p").arg(pkg);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("Failed invoking cargo build: {e}"))?;
    if out.status.success() {
        Ok(format!(
            "Rebuilt {} ({})",
            packages.join(", "),
            if release { "release" } else { "debug" }
        ))
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = stderr
            .lines()
            .rev()
            .take(8)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        Err(format!(
            "cargo build failed for {}: {}",
            packages.join(", "),
            tail.join(" | ")
        ))
    }
}

/// Spawns the updated on-disk `qioqio-desktop` executable detached so the caller can quit cleanly.
pub fn relaunch_desktop_executable_blocking(target_bin: &Path) -> Result<(), String> {
    if !target_bin.is_file() {
        return Err(format!("Desktop executable not found: {}", target_bin.display()));
    }
    Command::new(target_bin)
        .env("PATH", enriched_gui_path())
        .env("QIOQIO_DESKTOP_RELAUNCHING", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed relaunching {}: {e}", target_bin.display()))
}

fn short_fp(fp: &str) -> &str {
    &fp[..fp.len().min(8)]
}

/// Fast (~0.01ms) executable metadata stamp used to detect on-disk binary replacement without
/// hashing multi-hundred-megabyte debug executables.
#[must_use]
pub fn executable_file_stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Some(format!(
            "u:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.len(),
            mtime_nanos
        ))
    }
    #[cfg(not(unix))]
    {
        Some(format!("w:{}:{}", meta.len(), mtime_nanos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_obs() -> ConsistencyObservation {
        ConsistencyObservation {
            checked_at: "21:10:00".to_owned(),
            expected_profile: "debug".to_owned(),
            desktop_source_fp: "aaaaaaaaaaaaaaaa".to_owned(),
            expected_cli_fp: "bbbbbbbbbbbbbbbb".to_owned(),
            expected_daemon_fp: "cccccccccccccccc".to_owned(),
            workspace_root: Some(PathBuf::from("/repo")),
            desktop_exe_path: Some(PathBuf::from("/target/debug/qioqio-desktop")),
            running_desktop_sha256: Some("desk-sha-1".to_owned()),
            on_disk_desktop_sha256: Some("desk-sha-1".to_owned()),
            active_cli: Some(ProbedBinaryIdentity {
                path: PathBuf::from("/target/debug/qioqio-harness"),
                source_fingerprint: Some("bbbbbbbbbbbbbbbb".to_owned()),
                build_profile: Some("debug".to_owned()),
                build_timestamp: Some(1_796_735_000),
                binary_sha256: Some("cli-sha-1".to_owned()),
                legacy_unsupported: false,
            }),
            sibling_cli: None,
            running_daemon: Some(ProbedRunningDaemon {
                pid: Some(4242),
                source_fingerprint: Some("cccccccccccccccc".to_owned()),
                build_profile: Some("debug".to_owned()),
                build_timestamp: Some(1_796_735_000),
                binary_sha256: Some("daemon-sha-1".to_owned()),
            }),
            on_disk_daemon: Some(ProbedBinaryIdentity {
                path: PathBuf::from("/target/debug/qioqiod"),
                source_fingerprint: Some("cccccccccccccccc".to_owned()),
                build_profile: Some("debug".to_owned()),
                build_timestamp: Some(1_796_735_000),
                binary_sha256: Some("daemon-sha-1".to_owned()),
                legacy_unsupported: false,
            }),
        }
    }

    #[test]
    fn consistent_builds_report_zero_mismatches() {
        let report = evaluate_runtime_consistency(base_obs());
        assert!(!report.has_mismatch());
        assert!(report.mismatched_components().is_empty());
        assert!(report.workspace_packages_to_rebuild().is_empty());
    }

    #[test]
    fn stale_legacy_cli_and_running_daemon_are_classified_precisely() {
        let mut obs = base_obs();
        // Legacy pre-feature CLI (e.g. 01:33 binary without build-info)
        obs.active_cli.as_mut().unwrap().legacy_unsupported = true;
        obs.active_cli.as_mut().unwrap().source_fingerprint = None;
        // Running daemon is older in memory, while on-disk qioqiod already matches
        obs.running_daemon.as_mut().unwrap().source_fingerprint = Some("0000000000000000".to_owned());

        let report = evaluate_runtime_consistency(obs);
        assert!(report.has_mismatch());
        assert_eq!(report.cli.status, ComponentConsistencyStatus::LegacyBuild);
        assert_eq!(report.daemon.status, ComponentConsistencyStatus::StaleRunning);
        assert_eq!(report.workspace_packages_to_rebuild(), vec!["qioqio-cli"]);
        assert!(report.needs_daemon_relaunch());
        assert_eq!(report.primary_action_label(Locale::ZhCn), "重编并重新拉起");
    }

    #[test]
    fn path_conflict_recommends_matching_sibling_cli_without_rebuild() {
        let mut obs = base_obs();
        obs.active_cli = Some(ProbedBinaryIdentity {
            path: PathBuf::from("/usr/local/bin/qioqio-harness"),
            source_fingerprint: Some("1111111111111111".to_owned()),
            build_profile: Some("release".to_owned()),
            build_timestamp: Some(1_700_000_000),
            binary_sha256: Some("old".to_owned()),
            legacy_unsupported: false,
        });
        obs.sibling_cli = Some(ProbedBinaryIdentity {
            path: PathBuf::from("/target/debug/qioqio-harness"),
            source_fingerprint: Some("bbbbbbbbbbbbbbbb".to_owned()),
            build_profile: Some("debug".to_owned()),
            build_timestamp: Some(1_796_735_000),
            binary_sha256: Some("cli-sha-1".to_owned()),
            legacy_unsupported: false,
        });

        let report = evaluate_runtime_consistency(obs);
        assert_eq!(report.cli.status, ComponentConsistencyStatus::PathConflict);
        assert_eq!(
            report.matching_cli_switch_path(),
            Some(PathBuf::from("/target/debug/qioqio-harness"))
        );
        assert!(report.workspace_packages_to_rebuild().is_empty());
    }

    #[test]
    fn rebuilt_on_disk_desktop_binary_flags_stale_running_desktop() {
        let mut obs = base_obs();
        obs.on_disk_desktop_sha256 = Some("desk-sha-2".to_owned());
        let report = evaluate_runtime_consistency(obs);
        assert_eq!(report.desktop.status, ComponentConsistencyStatus::StaleRunning);
        assert_eq!(
            report.desktop_relaunch_path(),
            Some(PathBuf::from("/target/debug/qioqio-desktop"))
        );
    }

    #[test]
    fn stopped_daemon_with_matching_disk_binary_is_not_a_mismatch() {
        let mut obs = base_obs();
        obs.running_daemon = None;
        let report = evaluate_runtime_consistency(obs);
        assert!(!report.has_mismatch());
        assert_eq!(report.daemon.status, ComponentConsistencyStatus::NotRunning);
    }

    #[test]
    fn daemon_build_timestamp_drift_flags_stale_running_without_sha256() {
        let mut obs = base_obs();
        obs.running_daemon.as_mut().unwrap().binary_sha256 = None;
        obs.on_disk_daemon.as_mut().unwrap().binary_sha256 = None;
        obs.running_daemon.as_mut().unwrap().build_timestamp = Some(1_796_735_000);
        obs.on_disk_daemon.as_mut().unwrap().build_timestamp = Some(1_796_736_000);
        let report = evaluate_runtime_consistency(obs);
        assert!(report.has_mismatch());
        assert_eq!(report.daemon.status, ComponentConsistencyStatus::StaleRunning);
        assert!(report.can_silent_auto_upgrade());
    }

    #[test]
    fn silent_auto_upgrade_gate_distinguishes_cli_daemon_from_desktop_relaunch() {
        // Consistent -> false
        assert!(!evaluate_runtime_consistency(base_obs()).can_silent_auto_upgrade());

        // Stale CLI in workspace -> true (can rebuild silently without closing Desktop)
        let mut cli_stale = base_obs();
        cli_stale.active_cli.as_mut().unwrap().source_fingerprint = Some("deadbeef00000000".into());
        assert!(evaluate_runtime_consistency(cli_stale).can_silent_auto_upgrade());

        // Stale CLI without workspace and without matching sibling -> false (cannot auto-upgrade)
        let mut cli_no_ws = base_obs();
        cli_no_ws.workspace_root = None;
        cli_no_ws.active_cli.as_mut().unwrap().source_fingerprint = Some("deadbeef00000000".into());
        assert!(!evaluate_runtime_consistency(cli_no_ws).can_silent_auto_upgrade());

        // Stale running Desktop -> false (requires user confirmation before quitting window)
        let mut desk_stale = base_obs();
        desk_stale.on_disk_desktop_sha256 = Some("desk-sha-new".into());
        assert!(!evaluate_runtime_consistency(desk_stale).can_silent_auto_upgrade());
    }
}
