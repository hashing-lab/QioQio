use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use qioqio_core::{TokenUsage, ToolCallId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{EvalError, EvalResult};

pub const CURRENT_EVAL_SCHEMA_VERSION: u32 = 1;

/// Environment overrides for the audit benchmark. They let the stock `eval` subcommand drive
/// skill ablations and sharded (parallel) runs without any CLI change.
/// Root of the built benchmark range (see `evals/scripts/import_dvd_v4.py`).
pub const ENV_BENCH_DIR: &str = "QIOQIO_EVAL_BENCH_DIR";
/// Directory receiving per-variant reports and per-trial trajectories.
pub const ENV_ARTIFACT_DIR: &str = "QIOQIO_EVAL_ARTIFACT_DIR";
/// Set by the orchestrator: run only this skill variant (child process mode).
pub const ENV_SKILL_VARIANT: &str = "QIOQIO_EVAL_SKILL_VARIANT";
/// Comma separated task ids to run (sharding); unset runs every task.
pub const ENV_TASK_FILTER: &str = "QIOQIO_EVAL_TASKS";
/// Instead of spawning children, merge the variant reports found under this directory.
pub const ENV_MERGE_DIR: &str = "QIOQIO_EVAL_MERGE_DIR";
/// Root the harness exposes as its builtin skills directory (`M02`).
pub const ENV_SKILLS_DIR: &str = "QIOQIO_SKILLS_DIR";

pub const DEFAULT_BENCH_DIR: &str = "/tmp/qioqio-bench-cache/bench";

fn env_path(key: &str, fallback: PathBuf) -> PathBuf {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or(fallback)
}

/// Task ids selected through [`ENV_TASK_FILTER`], if any.
pub fn task_filter() -> Option<BTreeSet<String>> {
    let raw = std::env::var(ENV_TASK_FILTER).ok()?;
    let ids: BTreeSet<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    (!ids.is_empty()).then_some(ids)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MockScript {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub turns: Vec<MockTurn>,
}

fn default_schema_version() -> u32 {
    CURRENT_EVAL_SCHEMA_VERSION
}

impl MockScript {
    pub fn from_file(path: impl AsRef<Path>) -> EvalResult<Self> {
        let path_ref = path.as_ref();
        let raw = std::fs::read_to_string(path_ref)?;
        Self::from_json_str(&raw, path_ref)
    }

    pub fn from_json_str(raw: &str, source: impl AsRef<Path>) -> EvalResult<Self> {
        let parsed: Self = serde_json::from_str(raw)?;
        if parsed.schema_version == 0 {
            return Err(EvalError::invalid_manifest(
                source.as_ref(),
                "mock script schema_version must be >= 1",
            ));
        }
        Ok(parsed)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MockTurn {
    #[serde(default = "default_worker_role")]
    pub role: String,
    pub action: MockTurnAction,
    #[serde(default)]
    pub response: Option<MockResponseSpec>,
    #[serde(default)]
    pub error: Option<MockErrorSpec>,
}

fn default_worker_role() -> String {
    "worker".to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MockTurnAction {
    Response,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MockResponseSpec {
    #[serde(default = "default_mock_model")]
    pub model: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<MockToolCallSpec>,
    #[serde(default)]
    pub usage: TokenUsage,
    #[serde(default = "default_finish_reason")]
    pub finish_reason: String,
}

fn default_mock_model() -> String {
    "mock-model".to_owned()
}

fn default_finish_reason() -> String {
    "stop".to_owned()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MockToolCallSpec {
    pub call_id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub opaque_state: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MockErrorSpec {
    pub kind: MockErrorKind,
    #[serde(default)]
    pub code: Option<u16>,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MockErrorKind {
    TransientRateLimit,
    TransientUnavailable,
    Permanent,
}

/// A skill variant of the ablation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillVariant {
    pub id: String,
    /// Directory exposed as the harness skills root. `None` means no skill at all.
    #[serde(default)]
    pub skills_dir: Option<PathBuf>,
    /// Only expose these skill sub-directories (those holding a `SKILL.md`). Empty = all.
    #[serde(default)]
    pub only: Vec<String>,
    /// Components (paths relative to each skill directory) to leave out of the staged copy,
    /// e.g. `references/x.md` or `scripts/y.py`. Used for component-wise ablation.
    #[serde(default)]
    pub without: Vec<PathBuf>,
}

/// Declares a skill ablation on a suite. When present, `eval` runs every variant in an
/// isolated child process and reports a GEPA comparison (see [`crate::gepa`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillAblationSpec {
    pub variants: Vec<SkillVariant>,
    /// Root of the built benchmark range; relative paths resolve against the suite file.
    #[serde(default)]
    pub bench_dir: Option<PathBuf>,
    /// Where reports and trajectories are written; relative to the suite file.
    #[serde(default)]
    pub artifact_dir: Option<PathBuf>,
}

impl SkillAblationSpec {
    pub fn bench_dir(&self) -> PathBuf {
        env_path(
            ENV_BENCH_DIR,
            self.bench_dir
                .clone()
                .unwrap_or_else(|| PathBuf::from(DEFAULT_BENCH_DIR)),
        )
    }

    pub fn artifact_dir(&self, suite_name: &str) -> PathBuf {
        env_path(
            ENV_ARTIFACT_DIR,
            self.artifact_dir.clone().unwrap_or_else(|| {
                let base = self
                    .bench_dir()
                    .parent()
                    .map(Path::to_path_buf)
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| PathBuf::from("/tmp"));
                base.join("artifacts").join(suite_name)
            }),
        )
    }

    pub fn variant(&self, id: &str) -> Option<&SkillVariant> {
        self.variants.iter().find(|v| v.id == id)
    }

    /// The variant selected by the orchestrator through the environment, if any.
    pub fn selected_variant(&self) -> Option<&SkillVariant> {
        let id = std::env::var(ENV_SKILL_VARIANT).ok()?;
        self.variant(id.trim())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalSuiteManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub suite_name: String,
    #[serde(default)]
    pub tasks: Vec<EvalTaskManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_ablation: Option<SkillAblationSpec>,
    /// File the manifest was loaded from; needed to re-invoke `eval` for each variant.
    #[serde(skip)]
    pub source: Option<PathBuf>,
}

impl EvalSuiteManifest {
    pub fn from_file(path: impl AsRef<Path>) -> EvalResult<Self> {
        let path_ref = path.as_ref();
        let raw = std::fs::read_to_string(path_ref)?;
        Self::from_json_str(&raw, path_ref)
    }

    pub fn from_json_str(raw: &str, source: impl AsRef<Path>) -> EvalResult<Self> {
        let mut parsed: Self = serde_json::from_str(raw)?;
        let base_dir = source.as_ref().parent();
        if let Some(dir) = base_dir
            && let Some(spec) = &mut parsed.skill_ablation
        {
            for path in spec
                .variants
                .iter_mut()
                .filter_map(|v| v.skills_dir.as_mut())
                .chain(spec.bench_dir.iter_mut())
                .chain(spec.artifact_dir.iter_mut())
            {
                if path.is_relative() {
                    *path = dir.join(&*path);
                }
            }
        }
        parsed.source = Some(source.as_ref().to_path_buf());
        for task in &mut parsed.tasks {
            if let Some(script_path) = &task.mock_script
                && script_path.is_relative()
                && let Some(dir) = base_dir
            {
                task.mock_script = Some(dir.join(script_path));
            }
            if let Some(overlay_path) = &task.profile_overlay
                && overlay_path.is_relative()
                && let Some(dir) = base_dir
            {
                task.profile_overlay = Some(dir.join(overlay_path));
            }
        }
        parsed.validate(source.as_ref())?;
        Ok(parsed)
    }

    pub fn validate(&self, source: &Path) -> EvalResult<()> {
        if self.schema_version == 0 {
            return Err(EvalError::invalid_manifest(
                source,
                "eval suite schema_version must be >= 1",
            ));
        }
        if self.suite_name.trim().is_empty() {
            return Err(EvalError::invalid_manifest(
                source,
                "eval suite_name must not be empty",
            ));
        }
        if self.tasks.is_empty() {
            return Err(EvalError::invalid_manifest(
                source,
                "eval suite must contain at least one task",
            ));
        }
        for task in &self.tasks {
            if task.id.trim().is_empty() {
                return Err(EvalError::invalid_manifest(
                    source,
                    "eval task id must not be empty",
                ));
            }
            if task.prompt.trim().is_empty() {
                return Err(EvalError::invalid_manifest(
                    source,
                    format!("eval task '{}' prompt must not be empty", task.id),
                ));
            }
            if task.repeats == 0 {
                return Err(EvalError::invalid_manifest(
                    source,
                    format!("eval task '{}' repeats must be >= 1", task.id),
                ));
            }
            if let Some(audit) = &task.audit
                && audit.case.trim().is_empty()
            {
                return Err(EvalError::invalid_manifest(
                    source,
                    format!("eval task '{}' references an empty audit case", task.id),
                ));
            }
        }
        if let Some(spec) = &self.skill_ablation {
            if spec.variants.is_empty() {
                return Err(EvalError::invalid_manifest(
                    source,
                    "skill ablation needs at least one variant",
                ));
            }
            let mut seen = BTreeSet::new();
            for variant in &spec.variants {
                if variant.id.trim().is_empty() || !seen.insert(variant.id.as_str()) {
                    return Err(EvalError::invalid_manifest(
                        source,
                        format!(
                            "skill variant ids must be non-empty and unique, got '{}'",
                            variant.id
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalTaskManifest {
    pub id: String,
    pub profile: String,
    #[serde(default)]
    pub model_profile: Option<String>,
    #[serde(default)]
    pub profile_overlay: Option<PathBuf>,
    pub prompt: String,
    #[serde(default)]
    pub mock_script: Option<PathBuf>,
    #[serde(default = "default_repeats")]
    pub repeats: usize,
    #[serde(default)]
    pub expected: EvalExpected,
    /// Links the task to a built audit case for Detect/Patch verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit: Option<AuditCaseRef>,
}

/// Reference to a built benchmark case (directory name under the suite's benchmark range).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditCaseRef {
    pub case: String,
}

fn default_repeats() -> usize {
    1
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalExpected {
    #[serde(default = "default_true")]
    pub must_pass_verification: bool,
    #[serde(default)]
    pub required_files: Vec<String>,
    /// Events that must occur in order on a regression trial's active lineage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_events: Vec<ExpectedTrajectoryEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExpectedTrajectoryEvent {
    CompactionCheckpoint {
        retained_tool_call: ToolCallId,
        retained_result_contains: String,
    },
    VerificationResult {
        verifier: String,
        passed: bool,
    },
    StopRetry {
        plugin_id: String,
    },
}

fn default_true() -> bool {
    true
}
