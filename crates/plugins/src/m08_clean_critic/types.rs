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

/// Concise broken-citation record persisted to `verification_status.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenCitationSummary {
    pub raw: String,
    pub reason: String,
}

/// Single verified, contradicted, or unverified source entry persisted in `verification_status.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedSourceEntry {
    pub index: usize,
    pub source_id: String,
    pub url: String,
    pub title: String,
    pub independence_key: String,
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_utc: Option<String>,
    /// One of `"verified"`, `"contradicted"`, or `"unverified"`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    #[serde(default)]
    pub contradicts: Vec<String>,
}

/// Deterministic zero-LLM ledger citation & contradiction verification artifact persisted to
/// `<research_dir>/verification_status.json` and mirrored to Blackboard key `research/verification`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchVerificationStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_path: Option<String>,
    pub all_valid: bool,
    pub total_citations: usize,
    pub valid_citations: usize,
    #[serde(default)]
    pub sources: Vec<VerifiedSourceEntry>,
    #[serde(default)]
    pub broken_citations: Vec<BrokenCitationSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contradiction_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub independence_warnings: Vec<String>,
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
    #[serde(default)]
    pub verify_external_citations_against_ledger: bool,
    #[serde(default)]
    pub min_independent_sources_per_key_claim: usize,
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
            verify_external_citations_against_ledger: false,
            min_independent_sources_per_key_claim: 0,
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
