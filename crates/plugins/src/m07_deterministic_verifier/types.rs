use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const PLUGIN_ID: &str = "m07_deterministic_verifier";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifierCommand {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub timeout_ms: u64,
    pub max_diagnostic_chars: usize,
    pub required: bool,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl VerifierCommand {
    pub fn new(name: impl Into<String>, program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            program: program.into(),
            args,
            cwd: None,
            timeout_ms: 120_000,
            max_diagnostic_chars: 4_000,
            required: true,
            env: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LightCheckRule {
    pub extension: String,
    pub command: Option<VerifierCommand>,
    pub validate_structured_syntax: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeterministicVerifierConfig {
    pub watched_write_tools: BTreeSet<String>,
    pub post_tool_rules: Vec<LightCheckRule>,
    pub post_tool_commands: Vec<VerifierCommand>,
    pub post_tool_fail_hard: bool,
    pub stop_checklist: Vec<VerifierCommand>,
    pub require_all_stop_checks_pass: bool,
    pub run_stop_without_writes: bool,
    #[serde(default = "default_true_opt")]
    pub fail_on_missing_verifier: bool,
    pub expose_verify_tool: bool,
}

impl Default for DeterministicVerifierConfig {
    fn default() -> Self {
        Self {
            watched_write_tools: ["write", "hashline_edit", "apply_patch"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            post_tool_rules: vec![
                LightCheckRule {
                    extension: "json".to_owned(),
                    command: None,
                    validate_structured_syntax: true,
                },
                LightCheckRule {
                    extension: "yaml".to_owned(),
                    command: None,
                    validate_structured_syntax: true,
                },
                LightCheckRule {
                    extension: "yml".to_owned(),
                    command: None,
                    validate_structured_syntax: true,
                },
            ],
            post_tool_commands: Vec::new(),
            post_tool_fail_hard: false,
            stop_checklist: Vec::new(),
            require_all_stop_checks_pass: true,
            run_stop_without_writes: true,
            fail_on_missing_verifier: true,
            expose_verify_tool: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeterministicVerifierOptions {
    pub anti_hallucination_audit: bool,
    pub require_non_empty_verification_output: bool,
    #[serde(default)]
    pub enforce_frontier_completeness: bool,
    #[serde(default)]
    pub target_flags: usize,
    #[serde(default = "default_true_opt")]
    pub enforce_breakthrough_audit: bool,
    /// Wall-clock budget occupancy (%) above which the frontier stop gate yields to salvage/harvest.
    #[serde(default = "default_wall_budget_yield_pct")]
    pub wall_budget_yield_pct: u8,
    /// Token budget occupancy (%) above which the frontier stop gate yields.
    #[serde(default = "default_token_budget_yield_pct")]
    pub token_budget_yield_pct: u8,
}

fn default_true_opt() -> bool {
    true
}

fn default_wall_budget_yield_pct() -> u8 {
    80
}

fn default_token_budget_yield_pct() -> u8 {
    95
}

impl Default for DeterministicVerifierOptions {
    fn default() -> Self {
        Self {
            anti_hallucination_audit: true,
            require_non_empty_verification_output: true,
            enforce_frontier_completeness: false,
            target_flags: 0,
            enforce_breakthrough_audit: true,
            wall_budget_yield_pct: default_wall_budget_yield_pct(),
            token_budget_yield_pct: default_token_budget_yield_pct(),
        }
    }
}

impl DeterministicVerifierOptions {
    pub fn with_anti_hallucination_audit(mut self, enabled: bool) -> Self {
        self.anti_hallucination_audit = enabled;
        self
    }

    pub fn with_require_non_empty_verification_output(mut self, require: bool) -> Self {
        self.require_non_empty_verification_output = require;
        self
    }

    pub fn with_enforce_frontier_completeness(mut self, enabled: bool) -> Self {
        self.enforce_frontier_completeness = enabled;
        self
    }

    pub fn with_target_flags(mut self, target_flags: usize) -> Self {
        self.target_flags = target_flags;
        self
    }

    pub fn with_enforce_breakthrough_audit(mut self, enabled: bool) -> Self {
        self.enforce_breakthrough_audit = enabled;
        self
    }

    pub fn with_wall_budget_yield_pct(mut self, pct: u8) -> Self {
        self.wall_budget_yield_pct = pct.clamp(1, 100);
        self
    }

    pub fn with_token_budget_yield_pct(mut self, pct: u8) -> Self {
        self.token_budget_yield_pct = pct.clamp(1, 100);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandCheckOutcome {
    pub name: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub diagnostic: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub passed: bool,
    pub outcomes: Vec<CommandCheckOutcome>,
    pub summary: String,
    pub diagnostics: Vec<String>,
}
