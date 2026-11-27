use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    BlackboardEntry, BlackboardEntryKind, BlackboardLayer, ChatMessage, CoreError, CoreResult,
    Durability, EventEnvelope, EventPayload, HarnessPlugin, HookDecision, LlmProvider, LlmRequest,
    PluginContext, PluginMetadata, ReasoningEffort, StopContext, Tool, ToolContext, ToolOutput,
    ToolSpec,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PLUGIN_ID: &str = "m08_clean_critic";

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

pub struct AnonymizedCandidate {
    pub candidate_label: String,
    pub candidate_key: String,
    pub task_prompt: String,
    pub submission_text: String,
    pub evidence_excerpts: Vec<String>,
}

pub struct Anonymizer;

impl Anonymizer {
    const COMMON_TOKENS: &'static [&'static str] = &[
        "claude",
        "anthropic",
        "openai",
        "gpt-4",
        "gpt-5",
        "codex",
        "gemini",
        "deepseek",
        "pi-agent",
        "pi-acp",
        "opencode",
    ];

    fn candidate_label(idx: usize) -> String {
        if idx < 26 {
            let letter = char::from(b'A' + u8::try_from(idx).unwrap_or(0));
            format!("Candidate {letter}")
        } else {
            format!("Candidate {}", idx + 1)
        }
    }

    fn redact_text(
        raw: &str,
        author_id: Option<&str>,
        author_model: Option<&str>,
        extra_tokens: &[String],
        redact_common: bool,
    ) -> String {
        let mut out = raw.to_owned();

        let mut author_terms: Vec<String> = Vec::new();
        if let Some(a) = author_id
            && !a.trim().is_empty()
        {
            author_terms.push(a.trim().to_owned());
        }
        for term in &author_terms {
            if let Ok(re) = Regex::new(&format!("(?i){}", regex::escape(term))) {
                out = re.replace_all(&out, "[REDACTED_AUTHOR]").into_owned();
            }
        }

        let mut model_terms: Vec<String> = Vec::new();
        if let Some(m) = author_model
            && !m.trim().is_empty()
        {
            model_terms.push(m.trim().to_owned());
        }
        for tok in extra_tokens {
            if !tok.trim().is_empty() {
                model_terms.push(tok.trim().to_owned());
            }
        }
        if redact_common {
            for tok in Self::COMMON_TOKENS {
                model_terms.push((*tok).to_owned());
            }
        }
        model_terms.sort_by_key(|t| std::cmp::Reverse(t.len()));
        model_terms.dedup();

        for term in &model_terms {
            if let Ok(re) = Regex::new(&format!("(?i){}", regex::escape(term))) {
                out = re.replace_all(&out, "[REDACTED_MODEL]").into_owned();
            }
        }
        out
    }

    pub fn anonymize(
        artifacts: &[ReviewArtifact],
        extra_identifiers: &[String],
        redact_common: bool,
    ) -> (Vec<AnonymizedCandidate>, BTreeMap<String, String>) {
        let mut out = Vec::with_capacity(artifacts.len());
        let mut label_to_key = BTreeMap::new();

        for (idx, art) in artifacts.iter().enumerate() {
            let label = Self::candidate_label(idx);
            label_to_key.insert(label.clone(), art.candidate_key.clone());

            let clean_prompt = Self::redact_text(
                &art.task_prompt,
                art.author_id.as_deref(),
                art.author_model.as_deref(),
                extra_identifiers,
                redact_common,
            );
            let clean_sub = Self::redact_text(
                &art.submission_text,
                art.author_id.as_deref(),
                art.author_model.as_deref(),
                extra_identifiers,
                redact_common,
            );
            let clean_ev = art
                .evidence_excerpts
                .iter()
                .map(|ev| {
                    Self::redact_text(
                        ev,
                        art.author_id.as_deref(),
                        art.author_model.as_deref(),
                        extra_identifiers,
                        redact_common,
                    )
                })
                .collect();

            out.push(AnonymizedCandidate {
                candidate_label: label,
                candidate_key: art.candidate_key.clone(),
                task_prompt: clean_prompt,
                submission_text: clean_sub,
                evidence_excerpts: clean_ev,
            });
        }

        (out, label_to_key)
    }
}

pub struct CitationVerifier;

impl CitationVerifier {
    pub fn extract_citations(text: &str) -> Vec<CitationRef> {
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();

        // Pattern 1: path:line(-end)? with optional symbol tag (`sym`), (sym), (`sym`), or ::sym
        let re_colon = Regex::new(
            r"`?(?P<path>(?:(?:\.\.?/)+|/)?[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)+|[A-Za-z0-9_.-]+\.[A-Za-z0-9_]+):(?P<line>\d+)(?:-(?P<end>\d+))?`?(?:\s*(?:\(`?(?P<sym1>[A-Za-z_][A-Za-z0-9_:]*)`?\)|::(?P<sym2>[A-Za-z_][A-Za-z0-9_:]*)|`(?P<sym3>[A-Za-z_][A-Za-z0-9_:]*)`))?",
        )
        .expect("valid citation regex");

        for cap in re_colon.captures_iter(text) {
            let raw = cap.get(0).map_or("", |m| m.as_str()).to_owned();
            let path_s = cap.name("path").map_or("", |m| m.as_str());
            if path_s.starts_with("http") || path_s.contains("://") {
                continue;
            }
            let line = cap
                .name("line")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let end_line = cap
                .name("end")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let symbol = cap
                .name("sym1")
                .or_else(|| cap.name("sym2"))
                .or_else(|| cap.name("sym3"))
                .map(|m| m.as_str().to_owned());
            let key = (path_s.to_owned(), line, end_line, symbol.clone());
            if seen.insert(key) {
                found.push(CitationRef {
                    raw,
                    path: PathBuf::from(path_s),
                    line,
                    end_line,
                    symbol,
                });
            }
        }

        // Pattern 2: path#Lline(-Lend)?
        let re_gh = Regex::new(
            r"(?P<path>(?:\.\.?/)?[A-Za-z0-9_./-]+\.[A-Za-z0-9_]+)#L(?P<line>\d+)(?:-L(?P<end>\d+))?",
        )
        .expect("valid github citation regex");

        for cap in re_gh.captures_iter(text) {
            let raw = cap.get(0).map_or("", |m| m.as_str()).to_owned();
            let path_s = cap.name("path").map_or("", |m| m.as_str());
            let line = cap
                .name("line")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let end_line = cap
                .name("end")
                .and_then(|m| m.as_str().parse::<usize>().ok());
            let key = (path_s.to_owned(), line, end_line, None);
            if seen.insert(key) {
                found.push(CitationRef {
                    raw,
                    path: PathBuf::from(path_s),
                    line,
                    end_line,
                    symbol: None,
                });
            }
        }

        found
    }

    pub fn verify_in_workspace(
        work_dir: &Path,
        citations: &[CitationRef],
        strict_line_symbol_match: bool,
    ) -> CitationVerificationReport {
        let canon_root = std::fs::canonicalize(work_dir);
        let mut broken = Vec::new();
        let mut valid = 0usize;

        for cit in citations {
            let Ok(root) = &canon_root else {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("cannot canonicalize work_dir '{}'", work_dir.display()),
                });
                continue;
            };

            let candidate = if cit.path.is_absolute() {
                cit.path.clone()
            } else {
                work_dir.join(&cit.path)
            };

            let Ok(canon_cand) = std::fs::canonicalize(&candidate) else {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("file not found on disk: '{}'", cit.path.display()),
                });
                continue;
            };

            if !canon_cand.starts_with(root) {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!(
                        "citation path '{}' escapes workspace root",
                        cit.path.display()
                    ),
                });
                continue;
            }

            if !canon_cand.is_file() {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("citation path '{}' is not a file", cit.path.display()),
                });
                continue;
            }

            let Ok(bytes) = std::fs::read(&canon_cand) else {
                broken.push(BrokenCitation {
                    citation: cit.clone(),
                    reason: format!("unable to read '{}'", cit.path.display()),
                });
                continue;
            };
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();

            if let Some(l) = cit.line {
                if l == 0 || l > lines.len() {
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason: format!(
                            "line {l} out of range for '{}' ({} lines)",
                            cit.path.display(),
                            lines.len()
                        ),
                    });
                    continue;
                }
                if let Some(end) = cit.end_line
                    && (end < l || end > lines.len())
                {
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason: format!(
                            "line range {l}-{end} invalid for '{}' ({} lines)",
                            cit.path.display(),
                            lines.len()
                        ),
                    });
                    continue;
                }
            }

            if let Some(sym) = &cit.symbol {
                let sym_found = if let Some(l) = cit.line {
                    let start_idx = l.saturating_sub(3);
                    let end_one_based = cit.end_line.unwrap_or(l).saturating_add(2).min(lines.len());
                    let window_hit = lines[start_idx.saturating_sub(1).min(lines.len())..end_one_based]
                        .iter()
                        .any(|line| line.contains(sym));
                    if window_hit {
                        true
                    } else if !strict_line_symbol_match {
                        text.contains(sym)
                    } else {
                        false
                    }
                } else {
                    text.contains(sym)
                };

                if !sym_found {
                    broken.push(BrokenCitation {
                        citation: cit.clone(),
                        reason: format!(
                            "symbol '{sym}' not found in '{}'",
                            cit.path.display()
                        ),
                    });
                    continue;
                }
            }

            valid += 1;
        }

        CitationVerificationReport {
            total_citations: citations.len(),
            valid_citations: valid,
            all_valid: broken.is_empty(),
            broken_citations: broken,
        }
    }
}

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
    panel: Vec<CriticPanelMember>,
}

impl CleanCriticPlugin {
    pub fn new(config: CleanCriticConfig, panel: Vec<CriticPanelMember>) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "clean_critic".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Capability,
                description: "Clean-context independent reviewer, weighted Rubric scorer, anonymized cross-model panel preserving minority dissent, and workspace-confined CitationVerifier.".to_owned(),
            },
            config,
            panel,
        }
    }

    pub fn config(&self) -> &CleanCriticConfig {
        &self.config
    }

    pub async fn review_single(
        &self,
        artifact: &ReviewArtifact,
        work_dir: &Path,
    ) -> CoreResult<PanelReviewReport> {
        self.review_panel(std::slice::from_ref(artifact), work_dir)
            .await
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
                // Strictly clean-context LlmRequest: 1 user message, 0 tools, 0 worker history!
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
                let explicit_pass = match parsed.verdict.as_deref().map(str::to_lowercase).as_deref()
                {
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

        Ok(PanelReviewReport {
            rubric_name: self.config.rubric.name.clone(),
            candidate_scores,
            winning_candidate_key,
            majority_passed,
            minority_dissents,
            citation_report,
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
        if !self.config.verify_on_stop {
            return Ok(HookDecision::Continue);
        }
        let Some(last_resp) = &stop_ctx.last_response else {
            return Ok(HookDecision::Continue);
        };

        let mut passed = true;
        let mut diagnostics = Vec::new();
        let mut review_payload = json!({});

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
                        diagnostics.push(format!("Broken citation '{}': {}", b.citation.raw, b.reason));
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

        let summary = if passed {
            "Clean critic verification passed".to_owned()
        } else {
            format!("Clean critic verification failed ({} issue(s))", diagnostics.len())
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

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{FinishReason, LlmResponse, TokenUsage};
    use std::sync::Mutex;
    use tempfile::TempDir;

    struct RecordingCriticLlm {
        id: String,
        response_json: String,
        captured: Arc<Mutex<Vec<LlmRequest>>>,
    }

    #[async_trait]
    impl LlmProvider for RecordingCriticLlm {
        fn provider_id(&self) -> &str {
            &self.id
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            self.captured.lock().unwrap().push(request.clone());
            Ok(LlmResponse {
                model: request.model,
                content: self.response_json.clone(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    #[tokio::test]
    async fn m08_zero_history_leakage_and_anonymization() {
        let dir = TempDir::new().unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let member = CriticPanelMember {
            critic_id: "critic-alpha".to_owned(),
            model: "critic-m1".to_owned(),
            provider: Arc::new(RecordingCriticLlm {
                id: "p1".to_owned(),
                response_json: json!({
                    "scores": {"correctness": 9.0, "evidence": 8.0, "safety": 9.0},
                    "verdict": "pass",
                    "summary": "solid implementation",
                    "dissent_notes": null
                })
                .to_string(),
                captured: Arc::clone(&captured),
            }),
            reasoning_effort: None,
        };

        let plugin = CleanCriticPlugin::new(CleanCriticConfig::default(), vec![member]);
        let artifact = ReviewArtifact {
            candidate_key: "agent-alpha-run".to_owned(),
            task_prompt: "Implement parser".to_owned(),
            submission_text: "Written by agent-alpha using claude-sonnet and codex.".to_owned(),
            evidence_excerpts: vec!["agent-alpha tested locally".to_owned()],
            author_id: Some("agent-alpha".to_owned()),
            author_model: Some("claude-sonnet".to_owned()),
        };

        let report = plugin.review_single(&artifact, dir.path()).await.unwrap();
        assert!(report.majority_passed);
        assert_eq!(
            report.winning_candidate_key.as_deref(),
            Some("agent-alpha-run")
        );

        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].messages.len(), 1);
        assert!(reqs[0].tools.is_empty());
        assert_eq!(reqs[0].reasoning_effort, Some(ReasoningEffort::High));
        let prompt = &reqs[0].messages[0].content;
        assert!(!prompt.contains("agent-alpha"));
        assert!(!prompt.contains("claude"));
        assert!(!prompt.contains("codex"));
        assert!(prompt.contains("[REDACTED_AUTHOR]"));
        assert!(prompt.contains("[REDACTED_MODEL]"));
    }

    #[tokio::test]
    async fn m08_weighted_rubric_and_minority_dissent() {
        let dir = TempDir::new().unwrap();
        let cap = Arc::new(Mutex::new(Vec::new()));
        let panel = vec![
            CriticPanelMember {
                critic_id: "c1".to_owned(),
                model: "m1".to_owned(),
                provider: Arc::new(RecordingCriticLlm {
                    id: "c1".to_owned(),
                    response_json: json!({
                        "scores": {"correctness": 9.0, "evidence": 9.0, "safety": 9.0},
                        "verdict": "pass",
                        "summary": "great",
                        "dissent_notes": null
                    })
                    .to_string(),
                    captured: Arc::clone(&cap),
                }),
                reasoning_effort: None,
            },
            CriticPanelMember {
                critic_id: "c2".to_owned(),
                model: "m2".to_owned(),
                provider: Arc::new(RecordingCriticLlm {
                    id: "c2".to_owned(),
                    response_json: json!({
                        "scores": {"correctness": 9.0, "evidence": 9.0, "safety": 9.0},
                        "verdict": "pass",
                        "summary": "approved",
                        "dissent_notes": null
                    })
                    .to_string(),
                    captured: Arc::clone(&cap),
                }),
                reasoning_effort: None,
            },
            CriticPanelMember {
                critic_id: "c3".to_owned(),
                model: "m3".to_owned(),
                provider: Arc::new(RecordingCriticLlm {
                    id: "c3".to_owned(),
                    response_json: json!({
                        "scores": {"correctness": 3.0, "evidence": 3.0, "safety": 3.0},
                        "verdict": "fail",
                        "summary": "missing null check",
                        "dissent_notes": "race condition on line 42"
                    })
                    .to_string(),
                    captured: Arc::clone(&cap),
                }),
                reasoning_effort: None,
            },
        ];

        let plugin = CleanCriticPlugin::new(CleanCriticConfig::default(), panel);
        let artifact = ReviewArtifact {
            candidate_key: "cand-1".to_owned(),
            task_prompt: "Check thread safety".to_owned(),
            submission_text: "Code looks clean".to_owned(),
            evidence_excerpts: Vec::new(),
            author_id: None,
            author_model: None,
        };

        let report = plugin.review_single(&artifact, dir.path()).await.unwrap();
        assert!(report.majority_passed);
        assert!((report.candidate_scores[0].weighted_score - 7.0).abs() < 1e-6);
        assert_eq!(report.minority_dissents.len(), 1);
        assert_eq!(report.minority_dissents[0].critic_label, "Critic 3");
        assert_eq!(report.minority_dissents[0].verdict, "fail");
        assert!(report.minority_dissents[0]
            .rationale
            .contains("race condition on line 42"));
    }

    #[test]
    fn m08_citation_verifier_disk_and_traversal() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn alpha() {}\npub fn beta() {}\n",
        )
        .unwrap();

        let text = "Verified `src/lib.rs:1` (`alpha`) and missing `src/missing.rs:5` and bad line `src/lib.rs:99` and missing sym `src/lib.rs:1` (`gamma`) and escape `../../etc/passwd:1`.";
        let cits = CitationVerifier::extract_citations(text);
        let report = CitationVerifier::verify_in_workspace(dir.path(), &cits, true);

        assert_eq!(report.valid_citations, 1);
        assert!(!report.all_valid);
        assert_eq!(report.broken_citations.len(), 4);
        assert!(report
            .broken_citations
            .iter()
            .any(|b| b.reason.contains("escapes workspace root") || b.reason.contains("not found")));
    }
}
