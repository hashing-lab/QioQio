pub mod anonymizer;
pub mod citations;
pub mod devils_advocate;
pub mod ledger_verify;
mod scoring;
mod tools;
pub mod types;

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery,
    BlackboardStore, CoreResult, Durability, EventEnvelope, EventPayload, HarnessPlugin,
    HookDecision, PluginContext, PluginMetadata, SessionId, StopContext, Tool,
};
use serde_json::{Value, json};

pub use anonymizer::{AnonymizedCandidate, Anonymizer};
pub use citations::CitationVerifier;
pub use devils_advocate::{
    DevilsAdvocateVerifier, FalsificationChallenge, FalsificationReport, FalsificationTarget,
    PanelDevilsAdvocateVerifier,
};
pub use ledger_verify::{
    RESEARCH_META_KEY, RESEARCH_VERIFICATION_KEY, canonical_url_match_key,
    persist_verification_status, resolve_research_paths, verify_research_citations_against_ledger,
};
use scoring::score_anonymized_candidate;
use tools::{CriticReviewTool, VerifyCitationsTool};
pub use types::{
    BrokenCitation, BrokenCitationSummary, CandidateScore, CitationRef, CitationVerificationReport,
    CleanCriticConfig, CleanCriticOptions, CriticPanelMember, DissentRecord, PLUGIN_ID,
    PanelReviewReport, ResearchVerificationStatus, ReviewArtifact, ReviewVerdict, Rubric,
    RubricCriterion, VerifiedSourceEntry,
};

pub struct CleanCriticPlugin {
    meta: PluginMetadata,
    config: CleanCriticConfig,
    options: CleanCriticOptions,
    panel: Vec<CriticPanelMember>,
    devils_advocate: Option<Arc<dyn DevilsAdvocateVerifier>>,
}

impl CleanCriticPlugin {
    pub fn new(config: CleanCriticConfig, panel: Vec<CriticPanelMember>) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "clean_critic".to_owned(),
                version: "0.2.0".to_owned(),
                durability: Durability::Capability,
                description: "Clean-context independent reviewer, weighted Rubric scorer, anonymized cross-model panel preserving minority dissent, test-tamper enforcement, Devil's Advocate verifier, and CitationVerifier.".to_owned(),
            },
            config,
            options: CleanCriticOptions::default(),
            panel,
            devils_advocate: None,
        }
    }

    pub fn with_options(mut self, options: CleanCriticOptions) -> Self {
        self.options = options;
        self
    }

    pub fn with_reject_test_tampering(mut self, reject: bool) -> Self {
        self.options.reject_test_tampering = reject;
        self
    }

    pub fn with_devils_advocate(mut self, verifier: Arc<dyn DevilsAdvocateVerifier>) -> Self {
        self.devils_advocate = Some(verifier);
        self
    }

    pub fn config(&self) -> &CleanCriticConfig {
        &self.config
    }

    pub fn options(&self) -> &CleanCriticOptions {
        &self.options
    }

    pub fn devils_advocate(&self) -> Option<&Arc<dyn DevilsAdvocateVerifier>> {
        self.devils_advocate.as_ref()
    }

    pub async fn check_test_tamper_flags(
        &self,
        blackboard: &dyn BlackboardStore,
        session_id: Option<&SessionId>,
    ) -> CoreResult<Vec<String>> {
        if !self.options.reject_test_tampering {
            return Ok(Vec::new());
        }
        let entries = blackboard
            .list(BlackboardQuery {
                prefix: Some(self.options.tamper_blackboard_prefix.clone()),
                top_k: 64,
                ..Default::default()
            })
            .await?;

        let mut violations = Vec::new();
        for entry in entries {
            if let Some(sid) = session_id
                && let Some(entry_sid) = entry.value.get("session_id").and_then(Value::as_str)
                && entry_sid != sid.as_str()
            {
                continue;
            }
            let hitl_approved = entry
                .value
                .get("hitl_approved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if hitl_approved && self.options.allow_hitl_approved_test_edits {
                continue;
            }
            let tool = entry
                .value
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("write_tool");
            let summary = entry
                .value
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("existing test assertion tampering detected");
            violations.push(format!(
                "unapproved existing test tampering flagged by M10 ({}) on '{}': {}",
                entry.key, tool, summary
            ));
        }
        Ok(violations)
    }

    pub async fn review_single(
        &self,
        artifact: &ReviewArtifact,
        work_dir: &Path,
    ) -> CoreResult<PanelReviewReport> {
        self.review_panel(std::slice::from_ref(artifact), work_dir)
            .await
    }

    pub async fn review_with_blackboard(
        &self,
        artifacts: &[ReviewArtifact],
        work_dir: &Path,
        blackboard: &dyn BlackboardStore,
        session_id: Option<&SessionId>,
    ) -> CoreResult<PanelReviewReport> {
        let mut report = self.review_panel(artifacts, work_dir).await?;
        let tamper_flags = self.check_test_tamper_flags(blackboard, session_id).await?;
        if !tamper_flags.is_empty() {
            report.majority_passed = false;
            report.verdict = ReviewVerdict::RequestChanges;
            for cs in &mut report.candidate_scores {
                cs.passed = false;
            }
            for flag in tamper_flags {
                report.minority_dissents.push(DissentRecord {
                    critic_label: "M10TestTamperGuard".to_owned(),
                    candidate_label: "Submission".to_owned(),
                    verdict: "REQUEST_CHANGES".to_owned(),
                    weighted_score: 0.0,
                    rationale: flag,
                });
            }
        }
        Ok(report)
    }

    pub async fn review_panel(
        &self,
        artifacts: &[ReviewArtifact],
        work_dir: &Path,
    ) -> CoreResult<PanelReviewReport> {
        let (anonymized, _label_map) = Anonymizer::anonymize(
            artifacts,
            &self.config.strip_identifiers,
            self.config.redact_common_model_tokens,
        );

        let mut all_citations = Vec::new();
        for art in artifacts {
            all_citations.extend(CitationVerifier::extract_citations(&art.submission_text));
            for ex in &art.evidence_excerpts {
                all_citations.extend(CitationVerifier::extract_citations(ex));
            }
        }
        let citation_report = if all_citations.is_empty() {
            None
        } else {
            Some(CitationVerifier::verify_in_workspace(
                work_dir,
                &all_citations,
                self.config.strict_line_symbol_match,
            ))
        };

        let rubric_json = serde_json::to_string_pretty(&self.config.rubric)?;
        let mut candidate_scores = Vec::with_capacity(anonymized.len());
        let mut minority_dissents = Vec::new();

        for cand in &anonymized {
            let (cand_score, dissents) = score_anonymized_candidate(
                cand,
                &self.config.rubric,
                &rubric_json,
                self.config.dissent_score_delta,
                &self.panel,
            )
            .await?;
            minority_dissents.extend(dissents);
            candidate_scores.push(cand_score);
        }

        let citations_ok = citation_report.as_ref().is_none_or(|r| r.all_valid);
        let winning_candidate_key = candidate_scores
            .iter()
            .filter(|c| c.passed)
            .max_by(|a, b| {
                a.weighted_score
                    .partial_cmp(&b.weighted_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|c| c.candidate_key.clone());

        let any_passed = candidate_scores.iter().any(|c| c.passed);
        let majority_passed =
            any_passed && (!self.config.require_valid_citations || citations_ok);
        let verdict = if majority_passed {
            ReviewVerdict::Approve
        } else {
            ReviewVerdict::RequestChanges
        };

        Ok(PanelReviewReport {
            rubric_name: self.config.rubric.name.clone(),
            candidate_scores,
            winning_candidate_key,
            majority_passed,
            minority_dissents,
            citation_report,
            verdict,
        })
    }
}

#[async_trait]
impl HarnessPlugin for CleanCriticPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(CriticReviewTool {
                config: self.config.clone(),
                panel: self.panel.clone(),
            }),
            Arc::new(VerifyCitationsTool {
                strict_line_symbol_match: self.config.strict_line_symbol_match,
            }),
        ]
    }

    async fn on_stop(
        &self,
        ctx: &PluginContext,
        stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        let tamper_reasons = self
            .check_test_tamper_flags(ctx.blackboard.as_ref(), Some(&ctx.session_id))
            .await?;

        if !self.config.verify_on_stop
            && !self.config.verify_external_citations_against_ledger
            && tamper_reasons.is_empty()
        {
            return Ok(HookDecision::Continue);
        }
        if stop_ctx.last_response.is_none()
            && !self.config.verify_external_citations_against_ledger
            && tamper_reasons.is_empty()
        {
            return Ok(HookDecision::Continue);
        }

        let mut passed = true;
        let mut diagnostics = Vec::new();
        let mut review_payload = json!({});

        if !tamper_reasons.is_empty() {
            passed = false;
            for reason in &tamper_reasons {
                diagnostics.push(format!("REQUEST_CHANGES: {reason}"));
            }
            review_payload["test_tamper_flags"] = json!(tamper_reasons);
        }

        if self.config.verify_external_citations_against_ledger {
            let (research_dir, report_path_opt) = resolve_research_paths(
                ctx.blackboard.as_ref(),
                &stop_ctx.work_dir,
                &ctx.session_id,
            )
            .await;
            let report_file_content = report_path_opt
                .as_deref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .filter(|s| !s.trim().is_empty());
            let (verify_text_opt, verified_report_path) = match report_file_content {
                Some(content) => (Some(content), report_path_opt),
                None => (stop_ctx.last_response.clone(), None),
            };
            if let Some(verify_text) = verify_text_opt {
                let status = verify_research_citations_against_ledger(
                    &verify_text,
                    verified_report_path.as_deref(),
                    &stop_ctx.work_dir,
                    &ctx.session_id,
                    ctx.blackboard.as_ref(),
                    self.config.strict_line_symbol_match,
                    self.config.min_independent_sources_per_key_claim,
                )
                .await?;
                let verification_file = persist_verification_status(&research_dir, &status)?;
                let status_val = serde_json::to_value(&status)?;
                ctx.blackboard
                    .write(BlackboardEntry::new(
                        RESEARCH_VERIFICATION_KEY,
                        BlackboardLayer::Core,
                        BlackboardEntryKind::Finding,
                        status_val.clone(),
                        ctx.agent_id.clone(),
                    ))
                    .await?;
                ctx.session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        ctx.executor_kind.clone(),
                        EventPayload::BlackboardMutation {
                            op: BlackboardOp::Write,
                            key: RESEARCH_VERIFICATION_KEY.to_owned(),
                            layer: BlackboardLayer::Core,
                            author: ctx.agent_id.clone(),
                        },
                    ))
                    .await?;
                review_payload["research_verification"] = status_val;
                review_payload["verification_status_path"] =
                    json!(verification_file.to_string_lossy());
                for warning in &status.contradiction_warnings {
                    diagnostics.push(format!("Contradiction disclosure warning: {warning}"));
                }
                for warning in &status.independence_warnings {
                    diagnostics.push(format!("Source independence note: {warning}"));
                }
                if !status.all_valid {
                    let retries_remaining = stop_ctx.stop_retry_count < stop_ctx.max_stop_retries;
                    for broken in &status.broken_citations {
                        diagnostics.push(format!(
                            "Broken citation '{}': {}",
                            broken.raw, broken.reason
                        ));
                    }
                    if retries_remaining {
                        passed = false;
                    } else {
                        diagnostics.push(
                            "Stop retries exhausted; allowing stop with unverified citations recorded in verification_status.json"
                                .to_owned(),
                        );
                    }
                }
            }
        }

        if self.config.verify_on_stop
            && let Some(last_resp) = &stop_ctx.last_response
        {
            if self.config.verify_citations_on_stop
                && !self.config.verify_external_citations_against_ledger
            {
                let citations = CitationVerifier::extract_citations(last_resp);
                if !citations.is_empty() {
                    let cit_report = CitationVerifier::verify_in_workspace(
                        &stop_ctx.work_dir,
                        &citations,
                        self.config.strict_line_symbol_match,
                    );
                    if self.config.require_valid_citations && !cit_report.all_valid {
                        passed = false;
                        for b in &cit_report.broken_citations {
                            diagnostics.push(format!(
                                "Broken citation '{}': {}",
                                b.citation.raw, b.reason
                            ));
                        }
                    }
                    review_payload["citation_report"] = serde_json::to_value(&cit_report)?;
                }
            }

            if !self.panel.is_empty() {
                let artifact = ReviewArtifact {
                    candidate_key: ctx.agent_id.as_str().to_owned(),
                    task_prompt: "Verify final output against rubric".to_owned(),
                    submission_text: last_resp.clone(),
                    evidence_excerpts: stop_ctx.diagnostics.clone(),
                    author_id: Some(ctx.agent_id.as_str().to_owned()),
                    author_model: None,
                };
                let report = self.review_single(&artifact, &stop_ctx.work_dir).await?;
                if !report.majority_passed {
                    passed = false;
                    for cs in &report.candidate_scores {
                        diagnostics.push(format!(
                            "Critic review failed (score {:.2}): {}",
                            cs.weighted_score, cs.summary
                        ));
                    }
                }
                for dissent in &report.minority_dissents {
                    diagnostics.push(format!(
                        "Minority dissent ({}, {} {:.2}): {}",
                        dissent.critic_label,
                        dissent.verdict,
                        dissent.weighted_score,
                        dissent.rationale
                    ));
                }
                review_payload["panel_report"] = serde_json::to_value(&report)?;
            }
        }

        let verdict = if passed {
            ReviewVerdict::Approve
        } else {
            ReviewVerdict::RequestChanges
        };
        review_payload["verdict"] = json!(verdict.as_str());

        let summary = if passed {
            "Clean critic verification passed".to_owned()
        } else if !tamper_reasons.is_empty() {
            format!(
                "REQUEST_CHANGES: Clean critic verification failed ({} issue(s))",
                diagnostics.len()
            )
        } else {
            format!(
                "Clean critic verification failed ({} issue(s))",
                diagnostics.len()
            )
        };

        ctx.blackboard
            .write(BlackboardEntry::new(
                "critic/latest_review",
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                review_payload,
                ctx.agent_id.clone(),
            ))
            .await?;

        ctx.session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                ctx.executor_kind.clone(),
                EventPayload::VerificationResult {
                    verifier: PLUGIN_ID.to_owned(),
                    passed,
                    summary: summary.clone(),
                    diagnostics: diagnostics.clone(),
                },
            ))
            .await?;

        if passed {
            Ok(HookDecision::Continue)
        } else {
            Ok(HookDecision::Retry {
                feedback: format!("[CleanCritic] {summary}:\n{}", diagnostics.join("\n")),
            })
        }
    }
}
