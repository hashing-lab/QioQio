pub mod anonymizer;
pub mod citations;
pub mod devils_advocate;
pub mod ledger_verify;
mod scoring;
mod tools;
pub mod types;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, Durability, EventEnvelope, EventPayload, HarnessPlugin,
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

const MAX_STOP_SUPPLEMENTAL_BYTES: usize = 32 * 1024;
const SHORT_STOP_RESPONSE_THRESHOLD_BYTES: usize = 600;
const SUBSTANTIVE_CLOSEOUT_SCAN_THRESHOLD_BYTES: usize = 4_000;
const SUBSTANTIVE_EARLIER_CITED_MIN_BYTES: usize = 400;
const SUBSTANTIVE_EARLIER_UNCITED_MIN_BYTES: usize = 1_200;
const SUBSTANTIVE_EARLIER_FULL_REPORT_MIN_BYTES: usize = 2_400;
const SUBSTANTIVE_EARLIER_POST_RETRY_MIN_BYTES: usize = 1_600;
const DEFAULT_MIN_CRITIC_WALL_BUDGET: Duration = Duration::from_secs(2);

fn truncate_utf8_bounded(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n... [truncated]", &text[..end])
}

pub struct CleanCriticPlugin {
    meta: PluginMetadata,
    config: CleanCriticConfig,
    options: CleanCriticOptions,
    panel: Vec<CriticPanelMember>,
    devils_advocate: Option<Arc<dyn DevilsAdvocateVerifier>>,
    wall_deadline: Arc<StdMutex<Option<Instant>>>,
    min_critic_wall_budget: Duration,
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
            wall_deadline: Arc::new(StdMutex::new(None)),
            min_critic_wall_budget: DEFAULT_MIN_CRITIC_WALL_BUDGET,
        }
    }

    pub fn with_wall_deadline(self, deadline: Instant) -> Self {
        self.set_wall_deadline(Some(deadline));
        self
    }

    pub fn with_optional_wall_deadline(self, deadline: Option<Instant>) -> Self {
        self.set_wall_deadline(deadline);
        self
    }

    pub fn with_min_critic_wall_budget(mut self, min_budget: Duration) -> Self {
        self.min_critic_wall_budget = min_budget;
        self
    }

    pub fn set_wall_deadline(&self, deadline: Option<Instant>) {
        if let Ok(mut guard) = self.wall_deadline.lock() {
            *guard = deadline;
        }
    }

    pub fn wall_deadline_handle(&self) -> Arc<StdMutex<Option<Instant>>> {
        Arc::clone(&self.wall_deadline)
    }

    async fn remaining_wall_budget(&self, ctx: &PluginContext) -> Option<Duration> {
        let from_deadline = self
            .wall_deadline
            .lock()
            .ok()
            .and_then(|guard| *guard)
            .map(|dl| dl.saturating_duration_since(Instant::now()));
        let limits = ctx.session.budget_limits().await;
        let from_session = if limits.max_wall_secs > 0 {
            let usage = ctx.session.budget_usage().await;
            Some(Duration::from_secs(
                limits.max_wall_secs.saturating_sub(usage.elapsed_secs),
            ))
        } else {
            None
        };
        match (from_deadline, from_session) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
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
        self.review_panel_with_deadline(std::slice::from_ref(artifact), work_dir, None)
            .await
    }

    pub async fn review_single_with_deadline(
        &self,
        artifact: &ReviewArtifact,
        work_dir: &Path,
        deadline: Option<Instant>,
    ) -> CoreResult<PanelReviewReport> {
        self.review_panel_with_deadline(std::slice::from_ref(artifact), work_dir, deadline)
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
        self.review_panel_with_deadline(artifacts, work_dir, None)
            .await
    }

    pub async fn review_panel_with_deadline(
        &self,
        artifacts: &[ReviewArtifact],
        work_dir: &Path,
        deadline: Option<Instant>,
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
                deadline,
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

    async fn build_effective_stop_submission(
        &self,
        ctx: &PluginContext,
        stop_ctx: &StopContext,
        last_resp: &str,
    ) -> String {
        let mut effective_submission = last_resp.to_owned();
        let mut loaded_paths = BTreeSet::new();
        let mut supplemental_bytes = 0usize;

        let referenced_deliverables = CitationVerifier::load_referenced_markdown_deliverables(
            &stop_ctx.work_dir,
            last_resp,
            2,
            MAX_STOP_SUPPLEMENTAL_BYTES,
        );
        for (rel_path, content) in referenced_deliverables {
            loaded_paths.insert(rel_path.clone());
            supplemental_bytes = supplemental_bytes.saturating_add(content.len());
            effective_submission.push_str(&format!(
                "\n\n--- Referenced Workspace Deliverable: {rel_path} ---\n{content}"
            ));
        }

        let last_citations = CitationVerifier::extract_citations(&effective_submission);
        let last_trimmed = last_resp.trim();
        let sparse_last_response =
            last_citations.is_empty() || last_trimmed.len() < SHORT_STOP_RESPONSE_THRESHOLD_BYTES;
        let should_inspect_lineage = loaded_paths.is_empty()
            && (sparse_last_response
                || stop_ctx.stop_retry_count > 0
                || last_trimmed.len() < SUBSTANTIVE_CLOSEOUT_SCAN_THRESHOLD_BYTES);
        if !should_inspect_lineage {
            return effective_submission;
        }

        let lineage_events = if let Some(head) = &stop_ctx.last_head_event_id {
            ctx.event_log.lineage(head).await.unwrap_or_default()
        } else if let Ok(Some(head)) = ctx.event_log.head().await {
            ctx.event_log.lineage(&head).await.unwrap_or_default()
        } else {
            ctx.event_log.all_events().await.unwrap_or_default()
        };

        let has_non_critic_stop_retry = stop_ctx.stop_retry_count > 0
            || lineage_events.iter().any(|ev| {
                matches!(
                    &ev.payload,
                    EventPayload::HookDecision {
                        stage: qioqio_core::HookStage::OnStop,
                        plugin_id,
                        decision,
                        ..
                    } if plugin_id != PLUGIN_ID && decision == "retry"
                )
            });

        // 1. Recover the highest-signal earlier substantive ModelResponse from this agent in the
        // current active lineage (e.g., when a stop-gate retry produced a shorter close-out turn
        // summarizing an earlier full deliverable). Rank all eligible earlier turns by
        // `(has_md_deliverable, has_citations, byte_len)` so an earlier complete deliverable wins
        // over intermediate stop-gate close-out stubs.
        struct EarlierCandidate<'a> {
            rank: (bool, bool, usize),
            text: &'a str,
            md_deliverables: Vec<(String, String)>,
        }

        let mut skipped_matching_final = false;
        let mut best_earlier: Option<EarlierCandidate<'_>> = None;
        for ev in lineage_events.iter().rev() {
            if ev.agent_id != ctx.agent_id {
                continue;
            }
            let EventPayload::ModelResponse {
                content,
                tool_calls,
                ..
            } = &ev.payload
            else {
                continue;
            };
            let trimmed = content.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !skipped_matching_final && trimmed == last_trimmed {
                skipped_matching_final = true;
                continue;
            }
            if trimmed.len() < 200 {
                continue;
            }

            let remaining = MAX_STOP_SUPPLEMENTAL_BYTES.saturating_sub(supplemental_bytes);
            if remaining == 0 {
                break;
            }

            let earlier_cits = CitationVerifier::extract_citations(trimmed);
            let earlier_md = CitationVerifier::load_referenced_markdown_deliverables(
                &stop_ctx.work_dir,
                trimmed,
                2,
                remaining,
            );
            let much_larger_final_turn = tool_calls.is_empty()
                && trimmed.len() >= last_trimmed.len().saturating_mul(2);

            let eligible = if sparse_last_response {
                !earlier_md.is_empty()
                    || (!earlier_cits.is_empty()
                        && trimmed.len() >= SUBSTANTIVE_EARLIER_CITED_MIN_BYTES)
                    || (much_larger_final_turn
                        && trimmed.len() >= SUBSTANTIVE_EARLIER_UNCITED_MIN_BYTES)
            } else {
                tool_calls.is_empty()
                    && (!earlier_md.is_empty()
                        || (much_larger_final_turn
                            && (trimmed.len() >= SUBSTANTIVE_EARLIER_FULL_REPORT_MIN_BYTES
                                || (has_non_critic_stop_retry
                                    && trimmed.len() >= SUBSTANTIVE_EARLIER_POST_RETRY_MIN_BYTES))))
            };
            if !eligible {
                continue;
            }

            // If the current reply already carries citations (e.g. a concise fix after a
            // citation retry), avoid re-attaching an earlier turn whose stale citations fail.
            if !last_citations.is_empty() && !earlier_cits.is_empty() {
                let earlier_cit_rep = CitationVerifier::verify_in_workspace(
                    &stop_ctx.work_dir,
                    &earlier_cits,
                    self.config.strict_line_symbol_match,
                );
                if !earlier_cit_rep.all_valid {
                    continue;
                }
            }

            let rank = (!earlier_md.is_empty(), !earlier_cits.is_empty(), trimmed.len());
            if best_earlier
                .as_ref()
                .is_none_or(|best| rank > best.rank)
            {
                best_earlier = Some(EarlierCandidate {
                    rank,
                    text: trimmed,
                    md_deliverables: earlier_md,
                });
            }
        }

        if let Some(chosen) = best_earlier {
            for (rel_path, md_content) in chosen.md_deliverables {
                if loaded_paths.insert(rel_path.clone()) {
                    supplemental_bytes = supplemental_bytes.saturating_add(md_content.len());
                    effective_submission.push_str(&format!(
                        "\n\n--- Referenced Workspace Deliverable: {rel_path} ---\n{md_content}"
                    ));
                }
            }

            let remaining_after_md = MAX_STOP_SUPPLEMENTAL_BYTES.saturating_sub(supplemental_bytes);
            if remaining_after_md > 0 {
                let bounded = truncate_utf8_bounded(chosen.text, remaining_after_md);
                supplemental_bytes = supplemental_bytes.saturating_add(bounded.len());
                effective_submission.push_str(&format!(
                    "\n\n--- Earlier Session Response ---\n{bounded}"
                ));
            }
        }

        // 2. If still no deliverable loaded and the submission still lacks citations (or remains
        // very short), inspect markdown files explicitly written by this agent during this session.
        let remaining = MAX_STOP_SUPPLEMENTAL_BYTES.saturating_sub(supplemental_bytes);
        if loaded_paths.is_empty()
            && remaining > 0
            && (CitationVerifier::extract_citations(&effective_submission).is_empty()
                || effective_submission.trim().len() < SHORT_STOP_RESPONSE_THRESHOLD_BYTES)
        {
            let mut visible_md_paths = Vec::new();
            let mut hidden_md_paths = Vec::new();
            for ev in lineage_events.iter().rev() {
                if ev.agent_id != ctx.agent_id {
                    continue;
                }
                let EventPayload::ToolCall {
                    tool_name,
                    arguments,
                    ..
                } = &ev.payload
                else {
                    continue;
                };
                if !matches!(
                    tool_name.as_str(),
                    "write" | "hashline_edit" | "edit" | "apply_patch"
                ) {
                    continue;
                }
                let Some(path_str) = arguments
                    .get("path")
                    .or_else(|| arguments.get("file_path"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let normalized = path_str.trim().trim_start_matches("./");
                if normalized.starts_with('.') {
                    hidden_md_paths.push(normalized.to_owned());
                } else {
                    visible_md_paths.push(normalized.to_owned());
                }
            }
            visible_md_paths.extend(hidden_md_paths);
            if !visible_md_paths.is_empty() {
                let session_docs = CitationVerifier::load_markdown_deliverables_from_paths(
                    &stop_ctx.work_dir,
                    &visible_md_paths,
                    2,
                    remaining,
                );
                for (rel_path, content) in session_docs {
                    if loaded_paths.insert(rel_path.clone()) {
                        supplemental_bytes = supplemental_bytes.saturating_add(content.len());
                        effective_submission.push_str(&format!(
                            "\n\n--- Session Workspace Deliverable: {rel_path} ---\n{content}"
                        ));
                    }
                }
            }
        }

        // 3. Last-resort bounded fallback: if still no deliverable and zero citations exist, load
        // a unique non-hidden, non-boilerplate top-level markdown deliverable from work_dir.
        let remaining = MAX_STOP_SUPPLEMENTAL_BYTES.saturating_sub(supplemental_bytes);
        if loaded_paths.is_empty()
            && remaining > 0
            && CitationVerifier::extract_citations(&effective_submission).is_empty()
            && let Some((rel_path, content)) =
                CitationVerifier::find_unique_top_level_markdown_deliverable(
                    &stop_ctx.work_dir,
                    remaining,
                )
        {
            effective_submission.push_str(&format!(
                "\n\n--- Workspace Deliverable: {rel_path} ---\n{content}"
            ));
        }

        effective_submission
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
        let mut wall_budget_skipped = false;
        let mut allow_stop_on_wall_exhaustion = false;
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
            let wall_remaining = self.remaining_wall_budget(ctx).await;
            if let Some(rem) = wall_remaining
                && rem <= self.min_critic_wall_budget
            {
                wall_budget_skipped = true;
                allow_stop_on_wall_exhaustion = tamper_reasons.is_empty();
                diagnostics.push(format!(
                    "wall_budget_exhausted_skipping_critic: remaining wall budget ({:.1}s) <= minimum critic budget ({:.1}s); allowing completion without retry",
                    rem.as_secs_f64(),
                    self.min_critic_wall_budget.as_secs_f64()
                ));
                review_payload["wall_budget_skipped"] = json!(true);
                review_payload["wall_remaining_ms"] =
                    json!(u64::try_from(rem.as_millis()).unwrap_or(u64::MAX));
            } else {
                let effective_deadline = wall_remaining.map(|rem| Instant::now() + rem);
                let effective_submission = self
                    .build_effective_stop_submission(ctx, stop_ctx, last_resp)
                    .await;
                let mut citation_errors_emitted = false;

                if self.config.verify_citations_on_stop
                    && !self.config.verify_external_citations_against_ledger
                {
                    let citations = CitationVerifier::extract_citations(&effective_submission);
                    if !citations.is_empty() {
                        let cit_report = CitationVerifier::verify_in_workspace(
                            &stop_ctx.work_dir,
                            &citations,
                            self.config.strict_line_symbol_match,
                        );
                        if self.config.require_valid_citations && !cit_report.all_valid {
                            passed = false;
                            citation_errors_emitted = true;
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
                    let rem_for_panel = effective_deadline
                        .map(|dl| dl.saturating_duration_since(Instant::now()));
                    if let Some(rem) = rem_for_panel
                        && rem <= self.min_critic_wall_budget
                    {
                        wall_budget_skipped = true;
                        allow_stop_on_wall_exhaustion = tamper_reasons.is_empty();
                        diagnostics.push(format!(
                            "wall_budget_exhausted_skipping_critic: remaining wall budget ({:.1}s) <= minimum critic budget ({:.1}s); allowing completion without retry",
                            rem.as_secs_f64(),
                            self.min_critic_wall_budget.as_secs_f64()
                        ));
                        review_payload["wall_budget_skipped"] = json!(true);
                    } else {
                        let mut evidence_excerpts = stop_ctx.diagnostics.clone();
                        evidence_excerpts.extend(CitationVerifier::hydrate_verified_excerpts(
                            &stop_ctx.work_dir,
                            &effective_submission,
                            12,
                            12 * 1024,
                        ));
                        let artifact = ReviewArtifact {
                            candidate_key: ctx.agent_id.as_str().to_owned(),
                            task_prompt: "Verify final output (including any referenced workspace deliverable and verified disk excerpts) against rubric".to_owned(),
                            submission_text: effective_submission,
                            evidence_excerpts,
                            author_id: Some(ctx.agent_id.as_str().to_owned()),
                            author_model: None,
                        };
                        let panel_res = if let Some(rem) = rem_for_panel {
                            match tokio::time::timeout(
                                rem,
                                self.review_single_with_deadline(
                                    &artifact,
                                    &stop_ctx.work_dir,
                                    effective_deadline,
                                ),
                            )
                            .await
                            {
                                Ok(Ok(report)) => Some(report),
                                Ok(Err(CoreError::BudgetExceeded(_))) | Err(_) => {
                                    wall_budget_skipped = true;
                                    allow_stop_on_wall_exhaustion = tamper_reasons.is_empty();
                                    diagnostics.push(
                                        "wall_budget_exhausted_skipping_critic: clean-critic review timed out at wall-clock deadline; allowing completion without retry"
                                            .to_owned(),
                                    );
                                    review_payload["wall_budget_skipped"] = json!(true);
                                    review_payload["wall_budget_timed_out"] = json!(true);
                                    None
                                }
                                Ok(Err(err))
                                    if effective_deadline
                                        .is_some_and(|dl| Instant::now() >= dl) =>
                                {
                                    wall_budget_skipped = true;
                                    allow_stop_on_wall_exhaustion = tamper_reasons.is_empty();
                                    diagnostics.push(format!(
                                        "wall_budget_exhausted_skipping_critic: clean-critic review interrupted at wall-clock deadline ({err}); allowing completion without retry"
                                    ));
                                    review_payload["wall_budget_skipped"] = json!(true);
                                    review_payload["wall_budget_timed_out"] = json!(true);
                                    None
                                }
                                Ok(Err(err)) => return Err(err),
                            }
                        } else {
                            Some(self.review_single(&artifact, &stop_ctx.work_dir).await?)
                        };

                        if let Some(report) = panel_res {
                            if !report.majority_passed {
                                passed = false;
                                let mut emitted_candidate_failure = false;
                                for cs in &report.candidate_scores {
                                    if !cs.passed {
                                        emitted_candidate_failure = true;
                                        diagnostics.push(format!(
                                            "Critic review failed (score {:.2}): {}",
                                            cs.weighted_score, cs.summary
                                        ));
                                    }
                                }
                                if !emitted_candidate_failure {
                                    let score_summary = report
                                        .candidate_scores
                                        .first()
                                        .map(|cs| format!("{:.2}", cs.weighted_score))
                                        .unwrap_or_else(|| "n/a".to_owned());
                                    if let Some(cit_rep) = &report.citation_report
                                        && !cit_rep.all_valid
                                    {
                                        diagnostics.push(format!(
                                            "Rubric review passed (score {score_summary}), but citation verification failed ({} broken citation(s))",
                                            cit_rep.broken_citations.len()
                                        ));
                                        if !citation_errors_emitted {
                                            for b in &cit_rep.broken_citations {
                                                diagnostics.push(format!(
                                                    "Broken citation '{}': {}",
                                                    b.citation.raw, b.reason
                                                ));
                                            }
                                        }
                                    } else {
                                        diagnostics.push(format!(
                                            "Critic review did not pass overall gate (score {score_summary})"
                                        ));
                                    }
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
                }

                if !passed
                    && tamper_reasons.is_empty()
                    && !allow_stop_on_wall_exhaustion
                    && self
                        .remaining_wall_budget(ctx)
                        .await
                        .is_some_and(|rem| rem <= self.min_critic_wall_budget)
                {
                    allow_stop_on_wall_exhaustion = true;
                    diagnostics.push(
                        "wall_budget_exhausted_skipping_critic: wall-clock budget exhausted after review; allowing completion without retry"
                            .to_owned(),
                    );
                    review_payload["wall_budget_retry_skipped"] = json!(true);
                }
            }
        }

        let verdict = if passed {
            ReviewVerdict::Approve
        } else {
            ReviewVerdict::RequestChanges
        };
        review_payload["verdict"] = if wall_budget_skipped && tamper_reasons.is_empty() {
            json!("SKIPPED_WALL_BUDGET")
        } else {
            json!(verdict.as_str())
        };

        let summary = if wall_budget_skipped && tamper_reasons.is_empty() {
            "Clean critic skipped (wall_budget_exhausted_skipping_critic)".to_owned()
        } else if passed {
            "Clean critic verification passed".to_owned()
        } else if allow_stop_on_wall_exhaustion {
            format!(
                "Clean critic verification failed ({} issue(s); wall budget exhausted, skipping retry)",
                diagnostics.len()
            )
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

        let verification_passed = passed && !wall_budget_skipped;
        ctx.session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                ctx.executor_kind.clone(),
                EventPayload::VerificationResult {
                    verifier: PLUGIN_ID.to_owned(),
                    passed: verification_passed,
                    summary: summary.clone(),
                    diagnostics: diagnostics.clone(),
                },
            ))
            .await?;

        if passed || allow_stop_on_wall_exhaustion {
            Ok(HookDecision::Continue)
        } else {
            Ok(HookDecision::Retry {
                feedback: format!("[CleanCritic] {summary}:\n{}", diagnostics.join("\n")),
            })
        }
    }
}
