pub mod anonymizer;
pub mod citations;
pub mod devils_advocate;
pub mod types;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery, BlackboardStore,
    ChatMessage, CoreError, CoreResult, Durability, EventEnvelope, EventPayload, HarnessPlugin,
    HookDecision, LlmRequest, PluginContext, PluginMetadata, ReasoningEffort, SessionId,
    StopContext, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub use anonymizer::{AnonymizedCandidate, Anonymizer};
pub use citations::CitationVerifier;
pub use devils_advocate::{
    DevilsAdvocateVerifier, FalsificationChallenge, FalsificationReport, FalsificationTarget,
    PanelDevilsAdvocateVerifier,
};
pub use types::{
    BrokenCitation, CandidateScore, CitationRef, CitationVerificationReport, CleanCriticConfig,
    CleanCriticOptions, CriticPanelMember, DissentRecord, PLUGIN_ID, PanelReviewReport,
    ReviewArtifact, ReviewVerdict, Rubric, RubricCriterion,
};

#[derive(Debug, Deserialize)]
struct CriticRawResponse {
    #[serde(default)]
    scores: BTreeMap<String, f64>,
    #[serde(default)]
    verdict: Option<String>,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    dissent_notes: Option<String>,
    #[serde(default)]
    concerns: Option<String>,
}

fn extract_json_block(raw: &str) -> &str {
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

fn compute_weighted_score(rubric: &Rubric, scores: &BTreeMap<String, f64>) -> (f64, bool) {
    let mut weight_sum = 0.0_f64;
    let mut weighted_acc = 0.0_f64;
    let mut floors_ok = true;

    for crit in &rubric.criteria {
        let val = scores
            .get(&crit.id)
            .copied()
            .unwrap_or(0.0)
            .clamp(0.0, 10.0);
        if let Some(floor) = crit.min_score
            && val < floor
        {
            floors_ok = false;
        }
        weighted_acc += val * crit.weight;
        weight_sum += crit.weight;
    }

    let weighted = if weight_sum > 0.0 {
        weighted_acc / weight_sum
    } else if !scores.is_empty() {
        scores.values().copied().sum::<f64>() / (scores.len() as f64)
    } else {
        0.0
    };

    let passed = floors_ok && weighted >= rubric.pass_threshold;
    (weighted, passed)
}

const CLEAN_CRITIC_STATIC_PREFIX: &str = "You are an independent clean-context technical reviewer. Grade the anonymized submission strictly against the provided Rubric JSON schema. Respond ONLY with a single JSON object matching: {\"scores\": {<criterion_id>: <0..10 number>}, \"verdict\": \"pass\"|\"fail\", \"summary\": string, \"dissent_notes\": string|null}.";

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
            let prompt = format!(
                "Rubric:\n{rubric_json}\n\nSubmission Label: {}\nTask Prompt:\n{}\n\nSubmission:\n{}\n\nEvidence Excerpts:\n{}",
                cand.candidate_label,
                cand.task_prompt,
                cand.submission_text,
                if cand.evidence_excerpts.is_empty() {
                    "(none)".to_owned()
                } else {
                    cand.evidence_excerpts.join("\n---\n")
                }
            );

            if self.panel.is_empty() {
                return Err(CoreError::plugin(
                    PLUGIN_ID,
                    "no CriticPanelMember configured for clean_critic review",
                ));
            }

            struct MemberEval {
                critic_label: String,
                scores: BTreeMap<String, f64>,
                weighted: f64,
                verdict_pass: bool,
                summary: String,
                dissent_notes: Option<String>,
            }

            let mut evals = Vec::with_capacity(self.panel.len());
            for (idx, member) in self.panel.iter().enumerate() {
                let req = LlmRequest {
                    model: member.model.clone(),
                    static_system_prefix: CLEAN_CRITIC_STATIC_PREFIX.to_owned(),
                    messages: vec![ChatMessage::user(prompt.clone())],
                    tools: Vec::new(),
                    visible_tool_mask: None,
                    reasoning_effort: member.reasoning_effort.or(Some(ReasoningEffort::High)),
                    cache_hint: None,
                    temperature: Some(0.0),
                    max_tokens: None,
                    timeout_ms: None,
                };

                let resp = member.provider.complete(req).await?;
                let json_slice = extract_json_block(&resp.content);
                let parsed: CriticRawResponse =
                    serde_json::from_str(json_slice).map_err(|e| {
                        CoreError::plugin(
                            PLUGIN_ID,
                            format!(
                                "critic '{}' returned invalid JSON review: {e}",
                                member.critic_id
                            ),
                        )
                    })?;

                let (weighted, rubric_pass) =
                    compute_weighted_score(&self.config.rubric, &parsed.scores);
                let explicit_pass =
                    match parsed.verdict.as_deref().map(str::to_lowercase).as_deref() {
                        Some("pass") => true,
                        Some("fail") => false,
                        _ => rubric_pass,
                    };
                let verdict_pass = rubric_pass && explicit_pass;

                let notes = parsed
                    .dissent_notes
                    .or(parsed.concerns)
                    .filter(|s| !s.trim().is_empty());

                evals.push(MemberEval {
                    critic_label: format!("Critic {}", idx + 1),
                    scores: parsed.scores,
                    weighted,
                    verdict_pass,
                    summary: parsed.summary,
                    dissent_notes: notes,
                });
            }

            let mean_weighted =
                evals.iter().map(|e| e.weighted).sum::<f64>() / (evals.len() as f64);
            let pass_votes = evals.iter().filter(|e| e.verdict_pass).count();
            let fail_votes = evals.len().saturating_sub(pass_votes);
            let majority_verdict_pass =
                pass_votes > fail_votes && mean_weighted >= self.config.rubric.pass_threshold;

            let mut per_criterion_avg = BTreeMap::new();
            for crit in &self.config.rubric.criteria {
                let sum = evals
                    .iter()
                    .map(|e| e.scores.get(&crit.id).copied().unwrap_or(0.0))
                    .sum::<f64>();
                per_criterion_avg.insert(crit.id.clone(), sum / (evals.len() as f64));
            }

            for ev in &evals {
                let verdict_disagrees = ev.verdict_pass != majority_verdict_pass;
                let score_deviates =
                    (ev.weighted - mean_weighted).abs() > self.config.dissent_score_delta;
                let has_notes = ev.dissent_notes.is_some();

                if verdict_disagrees || score_deviates || has_notes {
                    let rationale = ev
                        .dissent_notes
                        .clone()
                        .unwrap_or_else(|| ev.summary.clone());
                    minority_dissents.push(DissentRecord {
                        critic_label: ev.critic_label.clone(),
                        candidate_label: cand.candidate_label.clone(),
                        verdict: if ev.verdict_pass {
                            "pass".to_owned()
                        } else {
                            "fail".to_owned()
                        },
                        weighted_score: ev.weighted,
                        rationale,
                    });
                }
            }

            let combined_summary = evals
                .iter()
                .map(|e| format!("{}: {}", e.critic_label, e.summary))
                .collect::<Vec<_>>()
                .join(" | ");

            candidate_scores.push(CandidateScore {
                candidate_label: cand.candidate_label.clone(),
                candidate_key: cand.candidate_key.clone(),
                weighted_score: mean_weighted,
                passed: majority_verdict_pass,
                per_criterion_avg,
                summary: combined_summary,
            });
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

        if !self.config.verify_on_stop && tamper_reasons.is_empty() {
            return Ok(HookDecision::Continue);
        }
        if stop_ctx.last_response.is_none() && tamper_reasons.is_empty() {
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

        if self.config.verify_on_stop
            && let Some(last_resp) = &stop_ctx.last_response
        {
            if self.config.verify_citations_on_stop {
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

struct CriticReviewTool {
    config: CleanCriticConfig,
    panel: Vec<CriticPanelMember>,
}

#[async_trait]
impl Tool for CriticReviewTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "task_prompt": {"type": "string"},
                "submission_text": {"type": "string"},
                "evidence_excerpts": {"type": "array", "items": {"type": "string"}},
                "author_id": {"type": "string"},
                "author_model": {"type": "string"},
                "verify_citations": {"type": "boolean"}
            }),
        );
        s.insert(
            "required".to_owned(),
            json!(["task_prompt", "submission_text"]),
        );
        ToolSpec::new(
            "critic_review",
            "Invokes clean-context anonymized rubric review panel and optional citation verification.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["review".to_owned(), "critic".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let task_prompt = args
            .get("task_prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("critic_review", "missing 'task_prompt'"))?
            .to_owned();
        let submission_text = args
            .get("submission_text")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("critic_review", "missing 'submission_text'"))?
            .to_owned();
        let evidence_excerpts = args
            .get("evidence_excerpts")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let author_id = args
            .get("author_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let author_model = args
            .get("author_model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let verify_citations = args
            .get("verify_citations")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let mut cfg = self.config.clone();
        if !verify_citations {
            cfg.require_valid_citations = false;
        }
        let plugin = CleanCriticPlugin::new(cfg, self.panel.clone());
        let artifact = ReviewArtifact {
            candidate_key: "submission".to_owned(),
            task_prompt,
            submission_text,
            evidence_excerpts,
            author_id,
            author_model,
        };
        let mut report = plugin.review_single(&artifact, &ctx.work_dir).await?;
        if !verify_citations {
            report.citation_report = None;
        }
        let out_text = serde_json::to_string_pretty(&report)?;
        if report.majority_passed {
            Ok(ToolOutput::ok(out_text))
        } else {
            Ok(ToolOutput::err(out_text))
        }
    }
}

struct VerifyCitationsTool {
    strict_line_symbol_match: bool,
}

#[async_trait]
impl Tool for VerifyCitationsTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "text": {"type": "string"},
                "citations": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "line": {"type": "integer"},
                            "end_line": {"type": "integer"},
                            "symbol": {"type": "string"}
                        },
                        "required": ["path"]
                    }
                }
            }),
        );
        ToolSpec::new(
            "verify_citations",
            "Verifies file/line/symbol citations against files inside the workspace root.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["review".to_owned(), "citations".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let mut citations = Vec::new();
        if let Some(text) = args.get("text").and_then(Value::as_str) {
            citations.extend(CitationVerifier::extract_citations(text));
        }
        if let Some(arr) = args.get("citations").and_then(Value::as_array) {
            for item in arr {
                let path = item
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CoreError::tool("verify_citations", "citation missing 'path'"))?;
                let line = item
                    .get("line")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok());
                let end_line = item
                    .get("end_line")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok());
                let symbol = item
                    .get("symbol")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                citations.push(CitationRef {
                    raw: path.to_owned(),
                    path: PathBuf::from(path),
                    line,
                    end_line,
                    symbol,
                });
            }
        }

        let report = CitationVerifier::verify_in_workspace(
            &ctx.work_dir,
            &citations,
            self.strict_line_symbol_match,
        );
        let text = serde_json::to_string_pretty(&report)?;
        if report.all_valid {
            Ok(ToolOutput::ok(text))
        } else {
            Ok(ToolOutput::err(text))
        }
    }
}
