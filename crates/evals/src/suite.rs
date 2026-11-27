use std::path::{Path, PathBuf};

use qioqio_core::TokenUsage;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{EvalError, EvalResult};

pub const CURRENT_EVAL_SCHEMA_VERSION: u32 = 1;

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalSuiteManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub suite_name: String,
    #[serde(default)]
    pub tasks: Vec<EvalTaskManifest>,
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
}

fn default_true() -> bool {
    true
}
