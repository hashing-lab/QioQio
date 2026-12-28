//! Deterministic session Fact Cloud curator for `M15` (`m15_fact_cloud`).
//!
//! Deduplicates staged facts against active records, redacts secret literals via `M10::Redactor`,
//! checks minimum evidence citations & anti-false-disproof `untested_gap` invariants, approves
//! grounded staged facts, and retracts ungrounded empty-evidence hypotheses.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use qioqio_core::{CoreError, CoreResult};
use qioqio_facts::{
    EvidenceKind, FactKind, FactQuery, FactStore, LifecycleState, NewEvidenceInput, NewFactInput,
    OriginRef, ReviseAction, ReviseFactRequest, ScopeSpec, VerificationStatus, Visibility,
};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::m08_clean_critic::{CitationRef, CitationVerifier};
use crate::m10_safety_guard::Redactor;
use crate::semantic_sieve::SemanticSieveHandle;

const MAX_HARVESTED_FACTS_PER_SESSION: usize = 12;
const MAX_RUNTIME_HARVEST_FACTS: usize = 4;
const MAX_HARVEST_TITLE_CHARS: usize = 120;
const MAX_HARVEST_CLAIM_CHARS: usize = 480;
const MAX_EVIDENCE_PER_FACT: usize = 4;
const MAX_DELIVERABLE_BYTES: usize = 32_768;

/// Domain-agnostic snapshot of a completed session passed to the deterministic `M15` harvester
/// prior to `curate_session_facts`.
#[derive(Clone, Debug, Default)]
pub struct SessionHarvestInput {
    pub session_id: String,
    pub agent_id: String,
    pub vault: String,
    pub subject: String,
    pub work_dir: PathBuf,
    pub final_output: String,
    pub earlier_responses: Vec<String>,
    pub blackboard_findings: Vec<(String, String, Vec<String>)>,
    /// Verified runtime tool-result event locators (`(locator, summary)`) captured from the
    /// session's append-only `EventLog`. Enables domain-agnostic fallback harvesting of
    /// structured session deliverables when a run has no local workspace `path:line` files.
    pub runtime_evidence: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactCuratorMode {
    #[default]
    Off,
    Inline,
    OnStopAsync,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactCurationReport {
    pub staged_scanned: usize,
    pub approved_count: usize,
    pub deduplicated_count: usize,
    pub pruned_count: usize,
    pub redacted_count: usize,
    pub dry_run: bool,
    pub notes: Vec<String>,
}

fn canonical_dedup_key(vault: &str, kind: &FactKind, surface: &str, title: &str) -> String {
    format!(
        "{}|{}|{}|{}",
        vault.trim().to_ascii_lowercase(),
        kind.as_str(),
        surface.trim().to_ascii_lowercase(),
        title.trim().to_ascii_lowercase(),
    )
}

pub fn curate_session_facts(
    store: &FactStore,
    session_id: Option<&str>,
    redactor: &Redactor,
    dry_run: bool,
) -> Result<FactCurationReport, String> {
    let mut report = FactCurationReport {
        dry_run,
        ..FactCurationReport::default()
    };
    let staged = store.list_staged(&[], 200).map_err(|e| e.to_string())?;
    let active = store
        .search(&FactQuery {
            include_staged: false,
            limit: 200,
            ..FactQuery::default()
        })
        .map_err(|e| e.to_string())?;

    let mut active_by_sha: HashMap<String, String> = HashMap::new();
    let mut active_by_key: HashMap<String, String> = HashMap::new();
    for hit in active
        .verified_and_active
        .into_iter()
        .chain(active.hypotheses)
        .chain(active.bounded_negative_findings)
    {
        let f = hit.fact;
        if !f.content_sha256.is_empty() {
            active_by_sha.insert(f.content_sha256.clone(), f.id.clone());
        }
        active_by_key.insert(
            canonical_dedup_key(&f.vault, &f.kind, &f.surface, &f.title),
            f.id,
        );
    }

    let actor = OriginRef::agent(
        "m15-curator",
        "curator",
        session_id.unwrap_or(""),
        "m15_curator",
    );
    let session_filter = session_id.map(str::trim).filter(|s| !s.is_empty());

    for fact in staged {
        if matches!(
            fact.verification_status,
            VerificationStatus::Superseded | VerificationStatus::Refuted
        ) {
            continue;
        }
        if let Some(sid) = session_filter
            && fact.origin.session_id.trim() != sid
            && !fact.origin.origin_key.contains(sid)
        {
            continue;
        }
        report.staged_scanned += 1;

        let clean_title = redactor.redact_str_sync(&fact.title);
        let clean_claim = redactor.redact_str_sync(&fact.claim);
        let mut current_title = fact.title.clone();
        if clean_title != fact.title || clean_claim != fact.claim {
            report.redacted_count += 1;
            current_title = clean_title.clone();
            if !dry_run {
                store
                    .revise_fact(ReviseFactRequest {
                        fact_id: fact.id.clone(),
                        actor: actor.clone(),
                        reason: "curator: redact sensitive literals".to_owned(),
                        authorized_write_vault: Some(fact.vault.clone()),
                        action: ReviseAction::UpdateClaim {
                            new_claim: clean_claim,
                            new_title: Some(clean_title),
                            new_scope: None,
                            new_untested_gap: None,
                        },
                    })
                    .map_err(|e| e.to_string())?;
            }
        }

        let dedup_key = canonical_dedup_key(&fact.vault, &fact.kind, &fact.surface, &current_title);
        let existing_dup = active_by_sha
            .get(&fact.content_sha256)
            .or_else(|| active_by_key.get(&dedup_key))
            .filter(|id| *id != &fact.id)
            .cloned();

        if let Some(dup_id) = existing_dup {
            report.deduplicated_count += 1;
            if !dry_run {
                store
                    .revise_fact(ReviseFactRequest {
                        fact_id: fact.id.clone(),
                        actor: actor.clone(),
                        reason: format!("curator: deduplicated against active fact {dup_id}"),
                        authorized_write_vault: Some(fact.vault.clone()),
                        action: ReviseAction::Supersede {
                            replacement_fact_id: dup_id,
                        },
                    })
                    .map_err(|e| e.to_string())?;
            }
            continue;
        }

        let detail = store
            .get_detail(&fact.id, false, true)
            .map_err(|e| e.to_string())?;
        let valid_evidence_count = detail
            .evidence
            .iter()
            .filter(|e| !e.retired && !e.locator.trim().is_empty())
            .count();

        if fact.kind == FactKind::NegativeFinding
            && fact
                .untested_gap
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            report.notes.push(format!(
                "kept staged negative finding '{}' without untested_gap",
                fact.id
            ));
            continue;
        }

        if valid_evidence_count == 0 && !fact.verification_status.is_verified_tier() {
            report.pruned_count += 1;
            if !dry_run {
                store
                    .revise_fact(ReviseFactRequest {
                        fact_id: fact.id.clone(),
                        actor: actor.clone(),
                        reason: "curator: pruned staged record with zero evidence citations"
                            .to_owned(),
                        authorized_write_vault: Some(fact.vault.clone()),
                        action: ReviseAction::Retract,
                    })
                    .map_err(|e| e.to_string())?;
            }
            continue;
        }

        let mark_verified = detail.independent_lineages >= 2
            || fact.verification_status == VerificationStatus::IndependentlyReproduced;
        report.approved_count += 1;
        if !dry_run {
            store
                .revise_fact(ReviseFactRequest {
                    fact_id: fact.id.clone(),
                    actor: actor.clone(),
                    reason: "curator: evidence-verified staged promotion".to_owned(),
                    authorized_write_vault: Some(fact.vault.clone()),
                    action: ReviseAction::ApproveStaged { mark_verified },
                })
                .map_err(|e| e.to_string())?;
        }
        active_by_key.insert(dedup_key, fact.id.clone());
        if !fact.content_sha256.is_empty() {
            active_by_sha.insert(fact.content_sha256, fact.id);
        }
    }

    Ok(report)
}

pub fn curate_facts_dir(
    facts_dir: &Path,
    session_id: Option<&str>,
    redactor: &Redactor,
    dry_run: bool,
) -> CoreResult<FactCurationReport> {
    let store = FactStore::open_dir(facts_dir)
        .map_err(|e| CoreError::plugin("m15_fact_cloud", e.to_string()))?;
    curate_session_facts(&store, session_id, redactor, dry_run)
        .map_err(|e| CoreError::plugin("m15_fact_cloud", e))
}

fn clip_clean_text(raw: &str, max_chars: usize) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let prefix: String = compact.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{prefix}...")
    } else {
        head
    }
}

fn strip_markdown_decorations(raw: &str) -> String {
    let mut s = raw.trim().trim_start_matches('#').trim().to_owned();
    s = s.replace(['`', '*'], "");
    s.trim_matches(|c: char| matches!(c, '-' | '—' | ':' | '•' | '·'))
        .trim()
        .to_owned()
}

fn strip_fenced_code_blocks(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn citation_locator(cit: &CitationRef) -> String {
    let path = cit.path.to_string_lossy().replace('\\', "/");
    match (cit.line, cit.end_line) {
        (Some(start), Some(end)) if end > start => format!("{path}:{start}-{end}"),
        (Some(start), _) => format!("{path}:{start}"),
        (None, _) => path,
    }
}

fn citation_surface(cit: &CitationRef) -> String {
    let path = cit
        .path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_owned();
    match cit.symbol.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(sym) => format!("code://{path}#{sym}"),
        None => format!("code://{path}"),
    }
}

fn citation_component(cit: &CitationRef) -> String {
    cit.path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn extract_verified_citations(work_dir: &Path, text: &str) -> Vec<CitationRef> {
    let cits = CitationVerifier::extract_citations(text);
    if cits.is_empty() {
        return Vec::new();
    }
    let report = CitationVerifier::verify_in_workspace(work_dir, &cits, false);
    if report.valid_citations == 0 {
        return Vec::new();
    }
    let broken: Vec<&CitationRef> = report
        .broken_citations
        .iter()
        .map(|b| &b.citation)
        .collect();
    cits.into_iter().filter(|c| !broken.contains(&c)).collect()
}

fn build_evidence_inputs(cits: &[CitationRef]) -> Vec<NewEvidenceInput> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for cit in cits {
        if out.len() >= MAX_EVIDENCE_PER_FACT {
            break;
        }
        let loc = citation_locator(cit);
        if loc.trim().is_empty() || !seen.insert(loc.clone()) {
            continue;
        }
        out.push(NewEvidenceInput {
            relation: Default::default(),
            evidence_kind: EvidenceKind::StaticCitation,
            locator: loc,
            content_sha256: None,
            summary: "verified workspace citation from session deliverable".to_owned(),
            upstream_lineage_key: None,
            ext: BTreeMap::new(),
        });
    }
    out
}

fn split_markdown_sections(text: &str) -> Vec<(String, String)> {
    let mut sections = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut current_body = String::new();
    let mut in_fence = false;

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
        }
        if !in_fence
            && (trimmed.starts_with("## ")
                || trimmed.starts_with("### ")
                || trimmed.starts_with("#### "))
        {
            if let Some(prev) = current_heading.take() {
                sections.push((prev, std::mem::take(&mut current_body)));
            }
            current_heading = Some(strip_markdown_decorations(trimmed));
            continue;
        }
        if current_heading.is_some() {
            current_body.push_str(line);
            current_body.push('\n');
        }
    }
    if let Some(prev) = current_heading {
        sections.push((prev, current_body));
    }
    sections
}

fn strip_bullet_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))
    {
        return Some(rest.trim());
    }
    let digits_len = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len > 0 && digits_len <= 3 {
        let after = &trimmed[digits_len..];
        if let Some(rest) = after.strip_prefix(". ").or_else(|| after.strip_prefix(") ")) {
            return Some(rest.trim());
        }
    }
    None
}

fn derive_clause_title(text: &str, fallback: &str) -> String {
    let cleaned = strip_markdown_decorations(text);
    for sep in [" — ", " - ", ": ", ". "] {
        if let Some((head, _)) = cleaned.split_once(sep) {
            let trimmed = head.trim();
            if trimmed.len() >= 8 {
                return clip_clean_text(trimmed, MAX_HARVEST_TITLE_CHARS);
            }
        }
    }
    let clipped = clip_clean_text(&cleaned, MAX_HARVEST_TITLE_CHARS);
    if clipped.len() >= 8 {
        clipped
    } else {
        clip_clean_text(fallback, MAX_HARVEST_TITLE_CHARS)
    }
}

struct HarvestedCandidate {
    title: String,
    claim: String,
    surface: String,
    component: String,
    evidence: Vec<NewEvidenceInput>,
}

fn collect_candidates_from_text(
    work_dir: &Path,
    text: &str,
    out: &mut Vec<HarvestedCandidate>,
    seen_keys: &mut BTreeSet<(String, String)>,
) {
    if out.len() >= MAX_HARVESTED_FACTS_PER_SESSION || text.trim().is_empty() {
        return;
    }

    // Pass 1: Structured Markdown sections (`##` / `###` / `####`) containing verified citations.
    for (heading, body) in split_markdown_sections(text) {
        if out.len() >= MAX_HARVESTED_FACTS_PER_SESSION {
            break;
        }
        let combined = format!("{heading}\n{body}");
        let verified = extract_verified_citations(work_dir, &combined);
        if verified.is_empty() {
            continue;
        }
        let body_plain = clip_clean_text(&strip_fenced_code_blocks(&body), MAX_HARVEST_CLAIM_CHARS);
        if body_plain.len() < 20 {
            continue;
        }
        let primary = &verified[0];
        let surface = citation_surface(primary);
        let fallback_title = citation_locator(primary);
        let title = if heading.len() >= 4 {
            clip_clean_text(&heading, MAX_HARVEST_TITLE_CHARS)
        } else {
            derive_clause_title(&body_plain, &fallback_title)
        };
        let key = (surface.to_ascii_lowercase(), title.to_ascii_lowercase());
        if !seen_keys.insert(key) {
            continue;
        }
        let evidence = build_evidence_inputs(&verified);
        if evidence.is_empty() {
            continue;
        }
        out.push(HarvestedCandidate {
            title,
            claim: body_plain,
            surface,
            component: citation_component(primary),
            evidence,
        });
    }

    // Pass 2: Cited bullet items (`- ` / `* ` / `1. `) not already covered above.
    let unfenced = strip_fenced_code_blocks(text);
    for line in unfenced.lines() {
        if out.len() >= MAX_HARVESTED_FACTS_PER_SESSION {
            break;
        }
        let Some(item) = strip_bullet_prefix(line) else {
            continue;
        };
        if item.len() < 24 {
            continue;
        }
        let verified = extract_verified_citations(work_dir, item);
        if verified.is_empty() {
            continue;
        }
        let primary = &verified[0];
        let surface = citation_surface(primary);
        let title = derive_clause_title(item, &citation_locator(primary));
        let claim = clip_clean_text(&strip_markdown_decorations(item), MAX_HARVEST_CLAIM_CHARS);
        if claim.len() < 20 {
            continue;
        }
        let key = (surface.to_ascii_lowercase(), title.to_ascii_lowercase());
        if !seen_keys.insert(key) {
            continue;
        }
        let evidence = build_evidence_inputs(&verified);
        if evidence.is_empty() {
            continue;
        }
        out.push(HarvestedCandidate {
            title,
            claim,
            surface,
            component: citation_component(primary),
            evidence,
        });
    }

    // Pass 3: Single cited paragraph fallback when text has verified citations without sections/bullets.
    if out.is_empty() {
        let verified = extract_verified_citations(work_dir, text);
        let plain = clip_clean_text(&unfenced, MAX_HARVEST_CLAIM_CHARS);
        if !verified.is_empty() && plain.len() >= 30 {
            let primary = &verified[0];
            let surface = citation_surface(primary);
            let title = derive_clause_title(&plain, &citation_locator(primary));
            let key = (surface.to_ascii_lowercase(), title.to_ascii_lowercase());
            let evidence = build_evidence_inputs(&verified);
            if !evidence.is_empty() && seen_keys.insert(key) {
                out.push(HarvestedCandidate {
                    title,
                    claim: plain,
                    surface,
                    component: citation_component(primary),
                    evidence,
                });
            }
        }
    }
}

fn extract_backtick_identifier(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let token = after[..end].trim();
        let is_hex_literal = token.len() >= 10
            && (token.starts_with("0x") || token.starts_with("0X"))
            && token[2..].bytes().all(|b| b.is_ascii_hexdigit());
        let valid = token.len() >= 3
            && token.len() <= 48
            && !is_hex_literal
            && !token.chars().any(char::is_whitespace)
            && !token.contains('{')
            && !token.contains('}')
            && token.chars().any(|c| c.is_ascii_alphanumeric());
        if valid {
            return Some(token.to_owned());
        }
        rest = &after[end + 1..];
    }
    None
}

fn is_low_signal_epilogue_heading(raw_title: &str) -> bool {
    let cleaned: String = raw_title
        .chars()
        .skip_while(|c| !c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let norm = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if norm.is_empty() {
        return true;
    }
    const EXACT: &[&str] = &[
        "summary",
        "final state",
        "final status",
        "status",
        "outcome",
        "outcomes",
        "conclusion",
        "next steps",
        "cleanup",
        "overview",
        "deliverable",
        "final deliverable",
        "results",
        "final results",
        "verification",
        "reproduction",
        "reproduction & records",
        "records",
        "timeline",
        "metrics",
        "stats",
        "persisted state",
        "epoch status",
        "epoch cleanup",
        "handoff",
        "epoch handoff",
    ];
    if EXACT.contains(&norm.as_str()) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "summary —",
        "summary -",
        "summary:",
        "frontier closure",
        "final state",
        "final status",
        "reproduction &",
        "status:",
    ];
    PREFIXES.iter().any(|p| norm.starts_with(p))
}

fn is_table_only_body(body: &str) -> bool {
    let non_empty: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.is_empty() {
        return true;
    }
    let table_lines = non_empty.iter().filter(|l| l.starts_with('|')).count();
    table_lines * 2 >= non_empty.len()
}

fn scrub_ephemeral_braced_tokens(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"\b[A-Za-z0-9_-]{2,20}\{[^\s\{\}]{14,}\}").expect("valid braced token regex")
    });
    re.replace_all(text, "[ephemeral-token-redacted]")
        .into_owned()
}

fn collect_runtime_deliverable_candidates(
    final_output: &str,
    subject: &str,
    runtime_evidence: &[(String, String)],
    out: &mut Vec<HarvestedCandidate>,
    seen_keys: &mut BTreeSet<(String, String)>,
) {
    let evidence: Vec<NewEvidenceInput> = runtime_evidence
        .iter()
        .take(2)
        .filter(|(loc, _)| !loc.trim().is_empty())
        .map(|(loc, summary)| NewEvidenceInput {
            relation: Default::default(),
            evidence_kind: EvidenceKind::RuntimeTrace,
            locator: loc.clone(),
            content_sha256: None,
            summary: if summary.trim().is_empty() {
                "verified runtime tool execution trace from session".to_owned()
            } else {
                clip_clean_text(summary, 160)
            },
            upstream_lineage_key: None,
            ext: BTreeMap::new(),
        })
        .collect();
    if evidence.is_empty() {
        return;
    }

    let fallback_subject = subject.trim();
    for (heading, body) in split_markdown_sections(final_output) {
        if out.len() >= MAX_RUNTIME_HARVEST_FACTS {
            break;
        }
        let combined = format!("{heading}\n{body}");
        // Anti-hallucination invariant: if a section cites file paths that failed disk
        // verification in Pass 1-3, never bypass citation verification via runtime fallback.
        if !CitationVerifier::extract_citations(&combined).is_empty() {
            continue;
        }
        let title = clip_clean_text(&heading, MAX_HARVEST_TITLE_CHARS);
        if title.len() < 4 || is_low_signal_epilogue_heading(&title) {
            continue;
        }
        let unfenced_body = strip_fenced_code_blocks(&body);
        if is_table_only_body(&unfenced_body) {
            continue;
        }
        let body_plain = scrub_ephemeral_braced_tokens(&clip_clean_text(
            &unfenced_body,
            MAX_HARVEST_CLAIM_CHARS,
        ));
        if body_plain.len() < 40 {
            continue;
        }
        let raw_anchor = extract_backtick_identifier(&heading)
            .or_else(|| extract_backtick_identifier(&body_plain))
            .unwrap_or_else(|| {
                if !fallback_subject.is_empty() {
                    fallback_subject.to_owned()
                } else {
                    "runtime".to_owned()
                }
            });
        let surface = format!("runtime://{raw_anchor}");
        let component = raw_anchor
            .split([':', '/', '.', '#'])
            .find(|s| !s.is_empty())
            .unwrap_or(&raw_anchor)
            .to_owned();
        let key = (surface.to_ascii_lowercase(), title.to_ascii_lowercase());
        if !seen_keys.insert(key) {
            continue;
        }
        out.push(HarvestedCandidate {
            title,
            claim: body_plain,
            surface,
            component,
            evidence: evidence.clone(),
        });
    }
}

/// Deterministically harvests grounded, disk-verified `Staged` fact candidates from a completed
/// session's deliverables (final output, referenced workspace `.md` reports, earlier substantive
/// lineage responses when the final turn is a close-out stub, and structured blackboard findings).
///
/// Strictly domain-agnostic: relies only on Markdown structure and disk-verified `path:line`
/// citations via `CitationVerifier`, redacts secret literals via `redactor`, and stages records
/// for immediate promotion/deduplication by [`curate_session_facts`].
pub fn harvest_session_candidates(
    store: &FactStore,
    input: &SessionHarvestInput,
    redactor: &Redactor,
) -> Result<usize, String> {
    if input.vault.trim().is_empty() || !input.work_dir.is_dir() {
        return Ok(0);
    }

    let mut source_texts: Vec<String> = Vec::new();
    let final_trimmed = input.final_output.trim();
    if !final_trimmed.is_empty() {
        source_texts.push(final_trimmed.to_owned());
        for (_, doc) in CitationVerifier::load_referenced_markdown_deliverables(
            &input.work_dir,
            final_trimmed,
            2,
            MAX_DELIVERABLE_BYTES,
        ) {
            source_texts.push(doc);
        }
    }

    let has_verified_in_primary = source_texts
        .iter()
        .any(|t| !extract_verified_citations(&input.work_dir, t).is_empty());
    if !has_verified_in_primary {
        for earlier in input.earlier_responses.iter().rev() {
            let trimmed = earlier.trim();
            if trimmed.len() < 40 {
                continue;
            }
            let mut local_docs = vec![trimmed.to_owned()];
            for (_, doc) in CitationVerifier::load_referenced_markdown_deliverables(
                &input.work_dir,
                trimmed,
                2,
                MAX_DELIVERABLE_BYTES,
            ) {
                local_docs.push(doc);
            }
            if local_docs
                .iter()
                .any(|t| !extract_verified_citations(&input.work_dir, t).is_empty())
            {
                source_texts.extend(local_docs);
                break;
            }
        }
    }

    let mut candidates = Vec::new();
    let mut seen_keys = BTreeSet::new();
    for src in &source_texts {
        collect_candidates_from_text(&input.work_dir, src, &mut candidates, &mut seen_keys);
        if candidates.len() >= MAX_HARVESTED_FACTS_PER_SESSION {
            break;
        }
    }

    for (title_raw, claim_raw, locators) in &input.blackboard_findings {
        if candidates.len() >= MAX_HARVESTED_FACTS_PER_SESSION {
            break;
        }
        let blob = format!("{title_raw}\n{claim_raw}\n{}", locators.join(" "));
        let verified = extract_verified_citations(&input.work_dir, &blob);
        if verified.is_empty() {
            continue;
        }
        let primary = &verified[0];
        let surface = citation_surface(primary);
        let title = clip_clean_text(&strip_markdown_decorations(title_raw), MAX_HARVEST_TITLE_CHARS);
        let claim = clip_clean_text(&strip_markdown_decorations(claim_raw), MAX_HARVEST_CLAIM_CHARS);
        if title.len() < 4 || claim.len() < 20 {
            continue;
        }
        let key = (surface.to_ascii_lowercase(), title.to_ascii_lowercase());
        if !seen_keys.insert(key) {
            continue;
        }
        let evidence = build_evidence_inputs(&verified);
        if evidence.is_empty() {
            continue;
        }
        candidates.push(HarvestedCandidate {
            title,
            claim,
            surface,
            component: citation_component(primary),
            evidence,
        });
    }

    if candidates.is_empty() && !input.runtime_evidence.is_empty() && !final_trimmed.is_empty() {
        collect_runtime_deliverable_candidates(
            final_trimmed,
            &input.subject,
            &input.runtime_evidence,
            &mut candidates,
            &mut seen_keys,
        );
    }

    if candidates.is_empty() {
        return Ok(0);
    }

    let origin = OriginRef::agent(
        if input.agent_id.trim().is_empty() {
            "agent"
        } else {
            input.agent_id.trim()
        },
        "curator",
        &input.session_id,
        "m15_session_harvester",
    );

    let mut staged_count = 0usize;
    for cand in candidates {
        let clean_title = redactor.redact_str_sync(&cand.title);
        let clean_claim = redactor.redact_str_sync(&cand.claim);
        let record_res = store.record_fact(NewFactInput {
            vault: input.vault.clone(),
            visibility: Visibility::Private,
            kind: FactKind::Observation,
            title: clean_title,
            claim: clean_claim,
            excerpt: None,
            surface: cand.surface,
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec {
                subject: input.subject.clone(),
                component: cand.component,
                version_range: String::new(),
                environment: String::new(),
                preconditions: Vec::new(),
                attributes: BTreeMap::new(),
            },
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Observed),
            lifecycle: Some(LifecycleState::Staged),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: Vec::new(),
            origin: origin.clone(),
            evidence: cand.evidence,
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: BTreeMap::new(),
        });
        if record_res.is_ok() {
            staged_count += 1;
        }
    }

    Ok(staged_count)
}

#[derive(Debug, Default, Deserialize)]
struct SieveDistilledFactItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    claim: String,
    #[serde(default)]
    component: String,
    #[serde(default)]
    surface_hint: String,
    #[serde(default)]
    evidence_locator: String,
}

#[derive(Debug, Default, Deserialize)]
struct SieveDistilledResponse {
    #[serde(default)]
    facts: Vec<SieveDistilledFactItem>,
}

const SIEVE_CURATOR_SYSTEM_PROMPT: &str = "\
You are a strict cross-session knowledge distiller (`SemanticSieve`). \
Given a completed session's tool trace evidence locators and notes, extract ONLY 0 to 3 \
genuinely reusable, generalizable technical mechanisms (root causes, library/protocol mechanics, \
runtime/tooling caveats, or failure-to-recovery lessons) that would help future independent tasks.\n\
HARD EXCLUSIONS:\n\
- NEVER extract facts about the agent harness's own internal tools, memory scopes, asset linking, \
handoff files, or compaction lifecycle (e.g. `asset_write`, `asset_search`, `fact_*`, `HANDOFF.md`, \
clean-epoch handoff, or compaction fatigue).\n\
- NEVER output one-off run summaries, final balances, status tallies, ephemeral tokens, or \
target-specific findings tied only to one repository's private filenames/addresses unless distilled \
into a reusable general mechanism.\n\
- If the session produced only unfinished exploration or housekeeping with no verified reusable \
technical lesson, return {\"facts\":[]}.\n\
Every extracted fact MUST cite one exact `evidence_locator` verbatim from the provided list. \
Output valid JSON ONLY matching:\n\
{\"facts\":[{\"title\":\"\",\"claim\":\"\",\"component\":\"\",\"surface_hint\":\"\",\"evidence_locator\":\"\"}]}";

fn is_harness_meta_fact(title: &str, claim: &str) -> bool {
    let combined = format!(
        "{} {}",
        title.to_ascii_lowercase(),
        claim.to_ascii_lowercase()
    );
    const META_MARKERS: &[&str] = &[
        "asset_write",
        "asset_search",
        "fact_record",
        "fact_search",
        "fact_revise",
        "fact_get",
        "fact_graph",
        "handoff.md",
        "compaction fatigue",
        "clean-epoch",
        "project asset scope",
        "m16 asset space",
        "m15 fact cloud",
    ];
    META_MARKERS.iter().any(|m| combined.contains(m))
}

/// Auxiliary-LLM (`SemanticSieve`) session fact distiller: extracts 0–3 context-independent,
/// generalizable technical facts grounded strictly in verified `session:<id>#event:<id>` locators
/// from `input.runtime_evidence`, redacted through `M10::Redactor`, and staged for immediate
/// deduplication/promotion by [`curate_session_facts`].
pub async fn distill_session_facts_with_sieve(
    store: &FactStore,
    input: &SessionHarvestInput,
    redactor: &Redactor,
    sieve: &SemanticSieveHandle,
) -> Result<usize, String> {
    Ok(distill_session_facts_with_sieve_checked(store, input, redactor, sieve)
        .await?
        .unwrap_or(0))
}

/// Returns `Ok(Some(staged_count))` when `SemanticSieve` returned a valid JSON decision (even
/// `Some(0)` when it deliberately judged that no reusable facts should be distilled), or
/// `Ok(None)` when `SemanticSieve` could not run / failed open so callers may fall back to
/// deterministic harvesting.
pub(crate) async fn distill_session_facts_with_sieve_checked(
    store: &FactStore,
    input: &SessionHarvestInput,
    redactor: &Redactor,
    sieve: &SemanticSieveHandle,
) -> Result<Option<usize>, String> {
    if input.vault.trim().is_empty() || input.runtime_evidence.is_empty() {
        return Ok(None);
    }

    let valid_locators: BTreeMap<String, String> = input
        .runtime_evidence
        .iter()
        .filter(|(loc, _)| !loc.trim().is_empty())
        .map(|(loc, sum)| (loc.clone(), sum.clone()))
        .collect();
    if valid_locators.is_empty() {
        return Ok(None);
    }

    let mut prompt = String::new();
    prompt.push_str("Verified runtime evidence locators (cite verbatim):\n");
    for (loc, sum) in input.runtime_evidence.iter().take(12) {
        let clean_sum = redactor.redact_str_sync(&clip_clean_text(sum, 180));
        prompt.push_str(&format!("- {loc}: {clean_sum}\n"));
    }
    if !input.earlier_responses.is_empty() {
        prompt.push_str("\nIntermediate findings:\n");
        let n = input.earlier_responses.len();
        let take_indices: Vec<usize> = if n <= 4 {
            (0..n).collect()
        } else {
            (0..4).map(|i| i * (n - 1) / 3).collect()
        };
        for idx in take_indices {
            let resp = &input.earlier_responses[idx];
            let clipped = redactor.redact_str_sync(&clip_clean_text(
                &strip_fenced_code_blocks(resp),
                500,
            ));
            if !clipped.is_empty() {
                prompt.push_str(&format!("- {clipped}\n"));
            }
        }
    }
    let final_clean = redactor.redact_str_sync(&clip_clean_text(
        &strip_fenced_code_blocks(&input.final_output),
        1_800,
    ));
    if !final_clean.is_empty() {
        prompt.push_str("\nFinal deliverable excerpt:\n");
        prompt.push_str(&final_clean);
    }

    let Some(parsed) = sieve
        .complete_json::<SieveDistilledResponse>(SIEVE_CURATOR_SYSTEM_PROMPT, &prompt, 768)
        .await
    else {
        return Ok(None);
    };

    let origin = OriginRef {
        origin_key: format!("{}@semantic_sieve", input.agent_id),
        model: input.agent_id.clone(),
        role: "semantic_sieve".to_owned(),
        session_id: input.session_id.clone(),
        agent_id: "m15_semantic_sieve".to_owned(),
        is_human: false,
    };

    let mut staged_count = 0usize;
    let mut seen_titles = BTreeSet::new();
    for item in parsed.facts.into_iter().take(3) {
        let locator = item.evidence_locator.trim();
        let Some(ev_summary) = valid_locators.get(locator) else {
            // Hard anti-hallucination gate: reject any fact citing a non-existent event locator.
            continue;
        };
        let raw_title = clip_clean_text(&strip_markdown_decorations(&item.title), MAX_HARVEST_TITLE_CHARS);
        if raw_title.len() < 6 || is_low_signal_epilogue_heading(&raw_title) {
            continue;
        }
        let raw_claim = scrub_ephemeral_braced_tokens(&clip_clean_text(
            &strip_fenced_code_blocks(&item.claim),
            MAX_HARVEST_CLAIM_CHARS,
        ));
        if raw_claim.len() < 32 || is_harness_meta_fact(&raw_title, &raw_claim) {
            continue;
        }
        if !seen_titles.insert(raw_title.to_ascii_lowercase()) {
            continue;
        }
        let clean_title = redactor.redact_str_sync(&raw_title);
        let clean_claim = redactor.redact_str_sync(&raw_claim);
        let clean_component = clip_clean_text(item.component.trim(), 48);
        let surface_anchor = {
            let hint = clip_clean_text(item.surface_hint.trim(), 48)
                .replace(' ', "_");
            if !hint.is_empty() {
                hint
            } else if !clean_component.is_empty() {
                clean_component.replace(' ', "_")
            } else if !input.subject.trim().is_empty() {
                input.subject.trim().to_owned()
            } else {
                "runtime".to_owned()
            }
        };
        let surface = if surface_anchor.contains("://") {
            surface_anchor
        } else {
            format!("runtime://{surface_anchor}")
        };

        let record_res = store.record_fact(NewFactInput {
            vault: input.vault.clone(),
            visibility: Visibility::Private,
            kind: FactKind::Mechanism,
            title: clean_title,
            claim: clean_claim,
            excerpt: None,
            surface,
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec {
                subject: input.subject.clone(),
                component: clean_component,
                version_range: String::new(),
                environment: String::new(),
                preconditions: Vec::new(),
                attributes: BTreeMap::new(),
            },
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Observed),
            lifecycle: Some(LifecycleState::Staged),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: vec!["semantic-sieve".to_owned()],
            origin: origin.clone(),
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::RuntimeTrace,
                locator: locator.to_owned(),
                content_sha256: None,
                summary: clip_clean_text(ev_summary, 160),
                upstream_lineage_key: None,
                ext: BTreeMap::new(),
            }],
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: BTreeMap::new(),
        });
        if record_res.is_ok() {
            staged_count += 1;
        }
    }

    Ok(Some(staged_count))
}
