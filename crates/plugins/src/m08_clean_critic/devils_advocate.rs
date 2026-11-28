use std::path::Path;

use async_trait::async_trait;
use qioqio_core::{ChatMessage, CoreError, CoreResult, LlmRequest, ReasoningEffort};
use serde::{Deserialize, Serialize};

use super::citations::CitationVerifier;
use super::types::{CriticPanelMember, PLUGIN_ID, ReviewVerdict};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FalsificationTarget {
    pub finding_id: String,
    pub title: String,
    pub claim: String,
    pub evidence_refs: Vec<String>,
    pub target_files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FalsificationChallenge {
    pub finding_id: String,
    pub falsified: bool,
    pub confidence: f64,
    pub counter_evidence: String,
    pub missing_preconditions: Vec<String>,
    pub verdict: ReviewVerdict,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FalsificationReport {
    pub challenges: Vec<FalsificationChallenge>,
    pub survived_count: usize,
    pub falsified_count: usize,
}

#[async_trait]
pub trait DevilsAdvocateVerifier: Send + Sync {
    async fn challenge_findings(
        &self,
        targets: &[FalsificationTarget],
        work_dir: &Path,
    ) -> CoreResult<FalsificationReport>;
}

const DEVILS_ADVOCATE_STATIC_PREFIX: &str = "You are an adversarial Devil's Advocate verifier. Your job is to falsify security/audit findings by identifying unreachable code paths, missing preconditions, existing mitigations, or invalid file/line citations. Respond ONLY with JSON: {\"falsified\": bool, \"confidence\": 0.0..1.0, \"counter_evidence\": string, \"missing_preconditions\": [string]}.";

#[derive(Debug, Deserialize)]
struct DevilsAdvocateRawResponse {
    #[serde(default)]
    falsified: bool,
    #[serde(default = "default_confidence")]
    confidence: f64,
    #[serde(default)]
    counter_evidence: String,
    #[serde(default)]
    missing_preconditions: Vec<String>,
}

fn default_confidence() -> f64 {
    0.5
}

fn extract_json_slice(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            return rest[..end].trim();
        }
    }
    if let (Some(open), Some(close)) = (trimmed.find('{'), trimmed.rfind('}'))
        && close >= open
    {
        return &trimmed[open..=close];
    }
    trimmed
}

pub struct PanelDevilsAdvocateVerifier {
    member: CriticPanelMember,
    verify_citations: bool,
    strict_line_symbol_match: bool,
}

impl PanelDevilsAdvocateVerifier {
    pub fn new(member: CriticPanelMember) -> Self {
        Self {
            member,
            verify_citations: true,
            strict_line_symbol_match: true,
        }
    }

    pub fn with_verify_citations(mut self, verify: bool, strict: bool) -> Self {
        self.verify_citations = verify;
        self.strict_line_symbol_match = strict;
        self
    }

    pub fn member(&self) -> &CriticPanelMember {
        &self.member
    }
}

#[async_trait]
impl DevilsAdvocateVerifier for PanelDevilsAdvocateVerifier {
    async fn challenge_findings(
        &self,
        targets: &[FalsificationTarget],
        work_dir: &Path,
    ) -> CoreResult<FalsificationReport> {
        let mut challenges = Vec::with_capacity(targets.len());
        let mut survived_count = 0usize;
        let mut falsified_count = 0usize;

        for target in targets {
            let mut broken_notes = Vec::new();
            if self.verify_citations {
                let mut refs = Vec::new();
                refs.extend(CitationVerifier::extract_citations(&target.claim));
                for ev in &target.evidence_refs {
                    refs.extend(CitationVerifier::extract_citations(ev));
                }
                if !refs.is_empty() {
                    let report = CitationVerifier::verify_in_workspace(
                        work_dir,
                        &refs,
                        self.strict_line_symbol_match,
                    );
                    for broken in report.broken_citations {
                        broken_notes.push(format!(
                            "broken citation '{}': {}",
                            broken.citation.raw, broken.reason
                        ));
                    }
                }
            }

            let prompt = format!(
                "Finding ID: {}\nTitle: {}\nClaim:\n{}\n\nEvidence Refs:\n{}\n\nTarget Files:\n{}\n\nCitation Pre-Check Notes:\n{}",
                target.finding_id,
                target.title,
                target.claim,
                if target.evidence_refs.is_empty() {
                    "(none)".to_owned()
                } else {
                    target.evidence_refs.join("\n")
                },
                if target.target_files.is_empty() {
                    "(none)".to_owned()
                } else {
                    target.target_files.join(", ")
                },
                if broken_notes.is_empty() {
                    "(all extracted citations valid or none)".to_owned()
                } else {
                    broken_notes.join("\n")
                }
            );

            let req = LlmRequest {
                model: self.member.model.clone(),
                static_system_prefix: DEVILS_ADVOCATE_STATIC_PREFIX.to_owned(),
                messages: vec![ChatMessage::user(prompt)],
                tools: Vec::new(),
                visible_tool_mask: None,
                reasoning_effort: self.member.reasoning_effort.or(Some(ReasoningEffort::High)),
                cache_hint: None,
                temperature: Some(0.0),
                max_tokens: None,
                timeout_ms: None,
            };

            let resp = self.member.provider.complete(req).await?;
            let json_slice = extract_json_slice(&resp.content);
            let parsed: DevilsAdvocateRawResponse =
                serde_json::from_str(json_slice).map_err(|e| {
                    CoreError::plugin(
                        PLUGIN_ID,
                        format!(
                            "devil's advocate '{}' returned invalid JSON: {e}",
                            self.member.critic_id
                        ),
                    )
                })?;

            let mut missing_preconditions = parsed.missing_preconditions;
            missing_preconditions.extend(broken_notes);

            let falsified = parsed.falsified || !missing_preconditions.is_empty();
            if falsified {
                falsified_count += 1;
            } else {
                survived_count += 1;
            }

            challenges.push(FalsificationChallenge {
                finding_id: target.finding_id.clone(),
                falsified,
                confidence: parsed.confidence.clamp(0.0, 1.0),
                counter_evidence: parsed.counter_evidence,
                missing_preconditions,
                verdict: if falsified {
                    ReviewVerdict::RequestChanges
                } else {
                    ReviewVerdict::Approve
                },
            });
        }

        Ok(FalsificationReport {
            challenges,
            survived_count,
            falsified_count,
        })
    }
}
