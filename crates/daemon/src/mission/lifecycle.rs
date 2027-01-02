//! Execution decoupling (`MissionUnitExecutor`), async advisor hooks, and Clean-Epoch
//! handoff/archiving utilities (`HANDOFF*.md`, `radix_state.json`, compact `M16` index).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use tokio::sync::watch;

use crate::error::DaemonResult;

use super::{
    MissionNotification, MissionRecord, MissionSummarySnapshot, MissionUnitRecord,
    PauseStateSignal,
};

/// How [`MissionUnitExecutor`] should launch a claimed unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnitLaunchMode {
    /// Brand-new epoch 1 unit execution.
    Fresh { session_dir: PathBuf },
    /// Exact-lineage Cold/Restart resume (`--resume ... --resume-continue`, 0 extra `UserInput`!).
    ResumeContinue {
        session_dir: PathBuf,
        events_log_path: PathBuf,
        head_event_id: Option<String>,
    },
    /// Clean-Epoch `E#N` launch carrying `radix_state.json` + compact `M16` index + archived `HANDOFF`.
    CleanEpoch {
        epoch: u32,
        session_dir: PathBuf,
        radix_state_path: Option<PathBuf>,
        compact_asset_index: Option<String>,
        archived_handoffs: Vec<PathBuf>,
        seed_prompt: String,
    },
}

/// Full launch context passed to [`MissionUnitExecutor::run_unit`].
#[derive(Clone, Debug)]
pub struct UnitLaunchContext {
    pub mission: MissionRecord,
    pub unit: MissionUnitRecord,
    pub mode: UnitLaunchMode,
    pub effective_prompt: String,
    pub pending_steer: Option<String>,
    pub untrusted_repo: bool,
}

/// Why a unit execution returned from [`MissionUnitExecutor::run_unit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnitTerminationReason {
    /// Unit completed normally.
    Completed,
    /// Cold suspend (`release_lock = true`): strictly NOT a Clean-Epoch yield!
    PausedReleaseLock,
    /// Clean-Epoch yield requested (e.g. `M17` `YieldSuggested` or epoch cap).
    YieldSuggested { reason: String },
    /// Clean-Epoch yield triggered by `M05`/`M17` compaction fatigue (`>= 4` compactions).
    CompactionFatigue { compactions: usize },
    /// Tier 1 unit budget exhausted.
    UnitBudgetExhausted,
    /// Cancelled by operator / shutdown.
    Cancelled,
    /// Failed with error message.
    Failed(String),
}

/// Execution outcome returned by [`MissionUnitExecutor::run_unit`].
#[derive(Clone, Debug)]
pub struct UnitRunOutcome {
    pub termination: UnitTerminationReason,
    pub session_id: Option<String>,
    pub session_dir: Option<PathBuf>,
    pub events_log_path: Option<PathBuf>,
    pub head_event_id: Option<String>,
    pub radix_state_path: Option<PathBuf>,
    pub tokens_used: u64,
    pub active_wall_secs: u64,
    pub verified_findings: usize,
    pub candidate_findings: usize,
    pub compact_asset_index: Option<String>,
}

impl UnitRunOutcome {
    #[must_use]
    pub fn completed() -> Self {
        Self {
            termination: UnitTerminationReason::Completed,
            session_id: None,
            session_dir: None,
            events_log_path: None,
            head_event_id: None,
            radix_state_path: None,
            tokens_used: 0,
            active_wall_secs: 0,
            verified_findings: 0,
            candidate_findings: 0,
            compact_asset_index: None,
        }
    }
}

/// Decouples `qioqio-daemon` from `qioqio-cli` runtime execution (`exec_run_with_resume` / child stdio).
#[async_trait]
pub trait MissionUnitExecutor: Send + Sync {
    /// Launches or resumes a unit until completion, cold suspend, clean-epoch yield, or failure.
    async fn run_unit(
        &self,
        ctx: UnitLaunchContext,
        pause_rx: watch::Receiver<PauseStateSignal>,
    ) -> DaemonResult<UnitRunOutcome>;

    /// Forwards a hot steering directive to a live `Running` or hot-`Paused` unit.
    async fn steer_running_unit(&self, unit: &MissionUnitRecord, message: &str) -> DaemonResult<()>;

    /// Optional out-of-band notification when `pause` is requested (in addition to `pause_rx`).
    async fn notify_pause(&self, _unit: &MissionUnitRecord, _release_lock: bool) -> DaemonResult<()> {
        Ok(())
    }

    /// Optional out-of-band notification when `resume` is requested (in addition to `pause_rx`).
    async fn notify_resume(&self, _unit: &MissionUnitRecord) -> DaemonResult<()> {
        Ok(())
    }

    /// Optional cancellation hook for a running unit.
    async fn cancel_running_unit(&self, _unit: &MissionUnitRecord) -> DaemonResult<()> {
        Ok(())
    }
}

/// Asynchronous out-of-band Radix v2 Advisor hook triggered on stall, epoch transition, or findings.
#[async_trait]
pub trait MissionAdvisorHook: Send + Sync {
    async fn on_milestone(
        &self,
        notification: MissionNotification,
        snapshot: MissionSummarySnapshot,
    ) -> DaemonResult<()>;
}

/// Artifacts materialized for Clean-Epoch `E#(N+1)` continuity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanEpochArtifacts {
    pub new_epoch: u32,
    pub new_session_dir: PathBuf,
    pub new_events_log_path: PathBuf,
    pub carried_radix_state_path: Option<PathBuf>,
    pub archived_handoff_path: Option<PathBuf>,
    pub seed_prompt: String,
}

fn is_handoff_markdown(name: &str) -> bool {
    name.starts_with("HANDOFF") && name.ends_with(".md")
}

fn collect_handoff_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_handoff_markdown)
        })
        .collect();
    paths.sort();
    paths
}

fn is_dir_writable(dir: &Path) -> bool {
    let Ok(meta) = fs::metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.permissions().readonly() {
        return false;
    }
    let probe = dir.join(format!(
        ".qioqio-write-probe.{}.{}",
        std::process::id(),
        &uuid::Uuid::new_v4().to_string()[..8]
    ));
    match fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Prepares Clean-Epoch `E#(unit.epoch + 1)` continuity artifacts:
/// - Creates `new_session_dir`
/// - Copies `radix_state.json` (if present in `prior_session_dir` or `unit.radix_state_path`)
/// - Archives any stray `HANDOFF*.md` from `prior_session_dir` (and `workdir` ONLY when writable
///   and `!untrusted_repo`) into `<new_session_dir>/HANDOFF.epoch-{prev_epoch}.md`
/// - Builds a structured `<mission_epoch_seed>` prompt carrying original task + `radix_state.json`
///   + compact `M16` index + archived `HANDOFF.epoch-{prev_epoch}.md` pointer.
pub fn prepare_clean_epoch_handoff(
    unit: &MissionUnitRecord,
    prior_session_dir: Option<&Path>,
    workdir: &Path,
    untrusted_repo: bool,
    new_session_dir: &Path,
    compact_asset_index: Option<&str>,
) -> DaemonResult<CleanEpochArtifacts> {
    prepare_clean_epoch_handoff_for_slots(
        unit,
        prior_session_dir,
        workdir,
        untrusted_repo,
        1,
        new_session_dir,
        compact_asset_index,
    )
}

fn strip_prior_epoch_seed_wrapper(prompt: &str) -> &str {
    let trimmed = prompt.trim();
    if trimmed.starts_with("<mission_epoch_seed ")
        && let Some(after_heading) = trimmed.split_once("## Original Task\n").map(|(_, rest)| rest)
    {
        let end = after_heading
            .find("\n## ")
            .or_else(|| after_heading.find("\n</mission_epoch_seed>"))
            .unwrap_or(after_heading.len());
        let extracted = after_heading[..end].trim();
        if !extracted.is_empty() {
            return extracted;
        }
    }
    trimmed
}

pub fn prepare_clean_epoch_handoff_for_slots(
    unit: &MissionUnitRecord,
    prior_session_dir: Option<&Path>,
    workdir: &Path,
    untrusted_repo: bool,
    max_slots: usize,
    new_session_dir: &Path,
    compact_asset_index: Option<&str>,
) -> DaemonResult<CleanEpochArtifacts> {
    fs::create_dir_all(new_session_dir)?;

    let prev_epoch = unit.epoch;
    let new_epoch = prev_epoch.saturating_add(1);
    let new_events_log_path = new_session_dir.join("events.jsonl");

    // 1. Carry `radix_state.json` into the new epoch session directory.
    let src_radix = prior_session_dir
        .map(|d| d.join("radix_state.json"))
        .filter(|p| p.is_file())
        .or_else(|| {
            unit.radix_state_path
                .as_deref()
                .map(PathBuf::from)
                .filter(|p| p.is_file())
        });
    let carried_radix_state_path = if let Some(src) = src_radix {
        let dst = new_session_dir.join("radix_state.json");
        fs::copy(&src, &dst)?;
        Some(dst)
    } else {
        None
    };

    // 2. Archive stray `HANDOFF*.md` from prior `session_dir` and (only when single-slot, writable
    // & trusted) `workdir`. Always write archive BEFORE removing source files.
    let mut handoff_sources = Vec::new();
    if let Some(prev_dir) = prior_session_dir {
        for p in collect_handoff_files(prev_dir) {
            handoff_sources.push((p, true));
        }
    }
    if max_slots <= 1 && !untrusted_repo && is_dir_writable(workdir) {
        for p in collect_handoff_files(workdir) {
            if !handoff_sources.iter().any(|(existing, _)| existing == &p) {
                handoff_sources.push((p, true));
            }
        }
    }

    let archived_handoff_path = if !handoff_sources.is_empty() {
        let archive_path = new_session_dir.join(format!("HANDOFF.epoch-{prev_epoch}.md"));
        let mut combined = String::new();
        let mut to_remove = Vec::new();
        for (idx, (src_path, remove_original)) in handoff_sources.into_iter().enumerate() {
            if let Ok(content) = fs::read_to_string(&src_path) {
                if idx > 0 {
                    combined.push_str("\n\n---\n\n");
                }
                let file_label = src_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("HANDOFF.md");
                let _ = writeln!(combined, "<!-- archived from: {file_label} -->");
                combined.push_str(content.trim_end());
                combined.push('\n');
                if remove_original {
                    to_remove.push(src_path);
                }
            }
        }
        if combined.is_empty() {
            None
        } else {
            fs::write(&archive_path, combined)?;
            for src_path in to_remove {
                let _ = fs::remove_file(&src_path);
            }
            Some(archive_path)
        }
    } else {
        None
    };

    // 3. Build structured `<mission_epoch_seed>` prompt without nesting prior wrappers.
    let original_task = strip_prior_epoch_seed_wrapper(&unit.prompt);
    let mut seed = String::new();
    let _ = writeln!(
        seed,
        "<mission_epoch_seed mission_id=\"{}\" unit_id=\"{}\" epoch=\"{}\">",
        unit.mission_id, unit.unit_id, new_epoch
    );
    let _ = writeln!(seed, "## Original Task\n{original_task}");
    if let Some(vantage) = unit.vantage.as_deref().filter(|s| !s.trim().is_empty()) {
        let _ = writeln!(seed, "\n## Vantage\n{vantage}");
    }
    if let Some(radix_path) = &carried_radix_state_path {
        let _ = writeln!(
            seed,
            "\n## Carried Radix Frontier State\npath: {}",
            radix_path.display()
        );
    }
    if let Some(index) = compact_asset_index.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = writeln!(seed, "\n## Compact Asset Index (M16)\n{index}");
    }
    if let Some(archive_path) = &archived_handoff_path {
        let _ = writeln!(
            seed,
            "\n## Archived Prior Epoch Handoff\npath: {}",
            archive_path.display()
        );
    }
    seed.push_str("</mission_epoch_seed>");

    Ok(CleanEpochArtifacts {
        new_epoch,
        new_session_dir: new_session_dir.to_path_buf(),
        new_events_log_path,
        carried_radix_state_path,
        archived_handoff_path,
        seed_prompt: seed,
    })
}
