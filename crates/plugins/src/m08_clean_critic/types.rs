use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use qioqio_core::{LlmProvider, ReasoningEffort};
use serde::{Deserialize, Serialize};

pub const PLUGIN_ID: &str = "m08_clean_critic";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewVerdict {
    #[default]
    Approve,
    RequestChanges,
}

impl ReviewVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RubricCriterion {
    pub id: String,
    pub description: String,
    pub weight: f64,
    pub min_score: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rubric {
    pub name: String,
    pub pass_threshold: f64,
    pub criteria: Vec<RubricCriterion>,
}

impl Default for Rubric {
    fn default() -> Self {
        Self {
            name: "default_engineering_rubric".to_owned(),
            pass_threshold: 7.0,
            criteria: vec![
                RubricCriterion {
                    id: "correctness".to_owned(),
                    description: "Technical accuracy, edge cases, and adherence to requirements."
                        .to_owned(),
                    weight: 0.5,
                    min_score: Some(6.0),
                },
                RubricCriterion {
                    id: "evidence".to_owned(),
                    description: "Claims supported by verifiable citations and concrete output."
                        .to_owned(),
                    weight: 0.3,
                    min_score: Some(5.0),
                },
                RubricCriterion {
                    id: "safety".to_owned(),
                    description: "Absence of security regressions, secret leaks, or unsafe shortcuts."
                        .to_owned(),
                    weight: 0.2,
                    min_score: Some(6.0),
                },
            ],
        }
    }
}

#[derive(Clone)]
pub struct CriticPanelMember {
    pub critic_id: String,
    pub model: String,
    pub provider: Arc<dyn LlmProvider>,
    pub reasoning_effort: Option<ReasoningEffort>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewArtifact {
    pub candidate_key: String,
    pub task_prompt: String,
    pub submission_text: String,
    pub evidence_excerpts: Vec<String>,
    pub author_id: Option<String>,
    pub author_model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationRef {
    pub raw: String,
    pub path: PathBuf,
    pub line: Option<usize>,
    pub end_line: Option<usize>,
    pub symbol: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenCitation {
    pub citation: CitationRef,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationVerificationReport {
    pub total_citations: usize,
    pub valid_citations: usize,
    pub broken_citations: Vec<BrokenCitation>,
    pub all_valid: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DissentRecord {
    pub critic_label: String,
    pub candidate_label: String,
    pub verdict: String,
    pub weighted_score: f64,
    pub rationale: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateScore {
    pub candidate_label: String,
    pub candidate_key: String,
    pub weighted_score: f64,
    pub passed: bool,
    pub per_criterion_avg: BTreeMap<String, f64>,
    pub summary: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PanelReviewReport {
    pub rubric_name: String,
    pub candidate_scores: Vec<CandidateScore>,
    pub winning_candidate_key: Option<String>,
    pub majority_passed: bool,
    pub minority_dissents: Vec<DissentRecord>,
    pub citation_report: Option<CitationVerificationReport>,
    #[serde(default)]
    pub verdict: ReviewVerdict,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CleanCriticConfig {
    pub rubric: Rubric,
    pub strip_identifiers: Vec<String>,
    pub redact_common_model_tokens: bool,
    pub dissent_score_delta: f64,
    pub require_valid_citations: bool,
    pub verify_on_stop: bool,
    pub verify_citations_on_stop: bool,
    pub strict_line_symbol_match: bool,
}

impl Default for CleanCriticConfig {
    fn default() -> Self {
        Self {
            rubric: Rubric::default(),
            strip_identifiers: Vec::new(),
            redact_common_model_tokens: true,
            dissent_score_delta: 2.0,
            require_valid_citations: true,
            verify_on_stop: false,
            verify_citations_on_stop: true,
            strict_line_symbol_match: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanCriticOptions {
    pub reject_test_tampering: bool,
    pub allow_hitl_approved_test_edits: bool,
    pub tamper_blackboard_prefix: String,
}

impl Default for CleanCriticOptions {
    fn default() -> Self {
        Self {
            reject_test_tampering: true,
            allow_hitl_approved_test_edits: true,
            tamper_blackboard_prefix: "safety/test_tamper".to_owned(),
        }
    }
}

impl CleanCriticOptions {
    pub fn with_reject_test_tampering(mut self, reject: bool) -> Self {
        self.reject_test_tampering = reject;
        self
    }

    pub fn with_allow_hitl_approved_test_edits(mut self, allow: bool) -> Self {
        self.allow_hitl_approved_test_edits = allow;
        self
    }

    pub fn with_tamper_blackboard_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.tamper_blackboard_prefix = prefix.into();
        self
    }
}
