//! Deterministic zero-LLM external URL, local snapshot anchor, and contradiction verification
//! against `M14` `EvidenceRecord`s and session `.qioqio/research/<session_id>/sources/*.meta.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use qioqio_core::{BlackboardStore, CoreError, CoreResult, SessionId, fnv1a_hex};
use qioqio_tools::web::{
    SourceSnapshotMeta, extract_independence_key, session_research_dir, session_sources_dir,
};
use serde_json::Value;

use crate::m14_frontier_ledger::{
    EvidenceRecord, SurfaceCanonicalizationMode, canonicalize_surface_key_with_mode,
    load_active_evidence,
};

use super::citations::CitationVerifier;
use super::types::{BrokenCitationSummary, ResearchVerificationStatus, VerifiedSourceEntry};

pub const RESEARCH_META_KEY: &str = "research/meta";
pub const RESEARCH_VERIFICATION_KEY: &str = "research/verification";

#[derive(Clone, Debug)]
struct SnapshotRecord {
    meta: SourceSnapshotMeta,
    snapshot_path: String,
}

/// Canonicalizes a URL for deterministic ledger/snapshot matching (lowercase scheme/host,
/// default ports stripped, `#fragment` & tracking params removed, trailing slash normalized).
pub fn canonical_url_match_key(url: &str) -> String {
    let canon = canonicalize_surface_key_with_mode(
        url.trim(),
        SurfaceCanonicalizationMode::ExactDocumentUri,
    );
    canon.trim_end_matches('/').to_owned()
}

fn load_snapshot_meta_dir(
    sources_dir: &Path,
    work_dir: &Path,
) -> Vec<SnapshotRecord> {
    let Ok(entries) = fs::read_dir(sources_dir) else {
        return Vec::new();
    };
    let mut meta_paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".meta.json"))
        })
        .collect();
    meta_paths.sort();

    let mut out = Vec::new();
    for path in meta_paths {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<SourceSnapshotMeta>(&raw) else {
            continue;
        };
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let stem = fname.trim_end_matches(".meta.json");
        let md_path = sources_dir.join(format!("{stem}.md"));
        let display_path = md_path
            .strip_prefix(work_dir)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| md_path.to_string_lossy().into_owned());
        out.push(SnapshotRecord {
            meta,
            snapshot_path: display_path,
        });
    }
    out
}

fn scan_session_snapshots(work_dir: &Path, session_id: &SessionId) -> Vec<SnapshotRecord> {
    let primary_dir = session_sources_dir(work_dir, session_id.as_str());
    let primary = load_snapshot_meta_dir(&primary_dir, work_dir);
    if !primary.is_empty() {
        return primary;
    }

    let research_root = work_dir.join(".qioqio").join("research");
    let Ok(entries) = fs::read_dir(&research_root) else {
        return Vec::new();
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();

    let mut fallback = Vec::new();
    for dir in subdirs {
        let sources_dir = dir.join("sources");
        if sources_dir.is_dir() {
            fallback.extend(load_snapshot_meta_dir(&sources_dir, work_dir));
        }
    }
    fallback
}

fn extract_evidence_urls(rec: &EvidenceRecord) -> Vec<String> {
    let mut out = Vec::new();
    let mut push_if_http = |cand: &str| {
        let trimmed = cand.trim();
        if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
            && !out.iter().any(|existing| existing == trimmed)
        {
            out.push(trimmed.to_owned());
        }
    };

    if let Some(prov) = &rec.provenance
        && let Some(loc) = prov.source_locator.as_deref()
    {
        push_if_http(loc);
    }
    if let Some(surf) = rec.target_surface.as_deref() {
        push_if_http(surf);
    }
    if let Value::Object(map) = &rec.value {
        for field in ["url", "source_url", "source_locator"] {
            if let Some(s) = map.get(field).and_then(Value::as_str) {
                push_if_http(s);
            }
        }
    }
    out
}

fn concise_evidence_excerpt(rec: &EvidenceRecord) -> Option<String> {
    if let Some(ex) = rec
        .provenance
        .as_ref()
        .and_then(|p| p.verbatim_excerpt.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(ex.to_owned());
    }
    match &rec.value {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().chars().take(240).collect()),
        Value::Object(map) => {
            for field in ["summary", "excerpt", "claim", "finding", "detail"] {
                if let Some(s) = map
                    .get(field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s.chars().take(240).collect());
                }
            }
            None
        }
        _ => None,
    }
}

/// Deterministically verifies all external URLs, local `path:line` snapshot citations, and
/// `provenance.contradicts` disclosures in `text` against session `EvidenceRecord`s and
/// `<work_dir>/.qioqio/research/<session_id>/sources/*.meta.json` (zero LLM calls).
#[allow(clippy::too_many_arguments)]
pub async fn verify_research_citations_against_ledger(
    text: &str,
    report_path: Option<&Path>,
    work_dir: &Path,
    session_id: &SessionId,
    blackboard: &dyn BlackboardStore,
    strict_line_symbol_match: bool,
    min_independent_sources_per_key_claim: usize,
) -> CoreResult<ResearchVerificationStatus> {
    let active_records = load_active_evidence(blackboard).await.unwrap_or_default();
    let verified_records: Vec<EvidenceRecord> = active_records
        .into_iter()
        .filter(|rec| !rec.evidence_event_id.trim().is_empty())
        .collect();

    let snapshots = scan_session_snapshots(work_dir, session_id);
    let mut snapshot_by_url: BTreeMap<String, SnapshotRecord> = BTreeMap::new();
    for snap in snapshots {
        let req_k = canonical_url_match_key(&snap.meta.requested_url);
        if !req_k.is_empty() {
            snapshot_by_url.entry(req_k).or_insert_with(|| snap.clone());
        }
        let fin_k = canonical_url_match_key(&snap.meta.final_url);
        if !fin_k.is_empty() {
            snapshot_by_url.insert(fin_k, snap);
        }
    }

    let mut evidence_by_url: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut record_by_ref: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, rec) in verified_records.iter().enumerate() {
        record_by_ref.insert(rec.id.clone(), idx);
        record_by_ref.insert(rec.key.clone(), idx);
        for url in extract_evidence_urls(rec) {
            let k = canonical_url_match_key(&url);
            if !k.is_empty() {
                evidence_by_url.entry(k.clone()).or_default().push(idx);
                record_by_ref.insert(k, idx);
            }
        }
    }

    // Build symmetric contradiction links so both sides of a contradiction receive a badge.
    let mut contradicts_for_record: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    for (idx, rec) in verified_records.iter().enumerate() {
        let Some(prov) = &rec.provenance else {
            continue;
        };
        for target_ref in &prov.contradicts {
            let trimmed = target_ref.trim();
            if trimmed.is_empty() {
                continue;
            }
            contradicts_for_record
                .entry(idx)
                .or_default()
                .insert(trimmed.to_owned());
            let target_lookup = if trimmed.starts_with("http://") || trimmed.starts_with("https://")
            {
                canonical_url_match_key(trimmed)
            } else {
                trimmed.to_owned()
            };
            if let Some(&counter_idx) = record_by_ref.get(&target_lookup) {
                contradicts_for_record
                    .entry(counter_idx)
                    .or_default()
                    .insert(rec.id.clone());
            }
        }
    }

    let cited_urls = CitationVerifier::extract_external_urls(text);
    let mut cited_canonical_urls: BTreeSet<String> = BTreeSet::new();
    let mut cited_record_indices: BTreeSet<usize> = BTreeSet::new();
    let mut sources: Vec<VerifiedSourceEntry> = Vec::new();
    let mut broken_citations: Vec<BrokenCitationSummary> = Vec::new();
    let mut valid_citations = 0usize;

    for (pos, raw_url) in cited_urls.iter().enumerate() {
        let index = pos + 1;
        let canon = canonical_url_match_key(raw_url);
        cited_canonical_urls.insert(canon.clone());

        let snap = snapshot_by_url.get(&canon);
        let ev_indices = evidence_by_url.get(&canon);

        if snap.is_none() && ev_indices.is_none_or(Vec::is_empty) {
            broken_citations.push(BrokenCitationSummary {
                raw: raw_url.clone(),
                reason: "External URL was not fetched or recorded in session evidence ledger or source snapshots"
                    .to_owned(),
            });
            sources.push(VerifiedSourceEntry {
                index,
                source_id: format!("unverified-{}", &fnv1a_hex(canon.as_bytes())[..8]),
                url: raw_url.clone(),
                title: raw_url.clone(),
                independence_key: extract_independence_key(raw_url),
                channel: "unknown".to_owned(),
                snapshot_path: None,
                fetched_at_utc: None,
                status: "unverified".to_owned(),
                excerpt: None,
                contradicts: Vec::new(),
            });
            continue;
        }

        valid_citations += 1;
        let mut contradicts: BTreeSet<String> = BTreeSet::new();
        let mut primary_rec: Option<&EvidenceRecord> = None;
        if let Some(indices) = ev_indices {
            for &idx in indices {
                cited_record_indices.insert(idx);
                if primary_rec.is_none() {
                    primary_rec = Some(&verified_records[idx]);
                }
                if let Some(cset) = contradicts_for_record.get(&idx) {
                    contradicts.extend(cset.iter().cloned());
                }
            }
        }

        let status = if !contradicts.is_empty() {
            "contradicted".to_owned()
        } else {
            "verified".to_owned()
        };
        let source_id = snap
            .map(|s| s.meta.source_id.clone())
            .or_else(|| primary_rec.map(|r| r.id.clone()))
            .unwrap_or_else(|| fnv1a_hex(canon.as_bytes())[..12].to_owned());
        let title = snap
            .map(|s| s.meta.title.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .or_else(|| primary_rec.map(|r| r.key.clone()))
            .unwrap_or_else(|| raw_url.clone());
        let independence_key = primary_rec
            .and_then(|r| r.provenance.as_ref())
            .and_then(|p| p.independence_key.as_deref())
            .filter(|k| !k.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                snap.map(|s| s.meta.independence_key.clone())
                    .filter(|k| !k.trim().is_empty())
            })
            .unwrap_or_else(|| extract_independence_key(raw_url));
        let channel = snap
            .map(|s| s.meta.channel.clone())
            .filter(|c| !c.trim().is_empty())
            .or_else(|| {
                primary_rec
                    .and_then(|r| r.provenance.as_ref())
                    .and_then(|p| p.channel.clone())
            })
            .unwrap_or_else(|| "ledger".to_owned());
        let snapshot_path = primary_rec
            .and_then(|r| r.provenance.as_ref())
            .and_then(|p| p.snapshot_locator.clone())
            .or_else(|| snap.map(|s| s.snapshot_path.clone()));
        let fetched_at_utc = snap
            .map(|s| s.meta.fetched_at_utc.clone())
            .or_else(|| primary_rec.map(|r| r.recorded_at.to_rfc3339()));
        let excerpt = primary_rec.and_then(concise_evidence_excerpt);

        sources.push(VerifiedSourceEntry {
            index,
            source_id,
            url: raw_url.clone(),
            title,
            independence_key,
            channel,
            snapshot_path,
            fetched_at_utc,
            status,
            excerpt,
            contradicts: contradicts.into_iter().collect(),
        });
    }

    // Verify local workspace / snapshot `path:line` anchors using existing workspace verifier.
    let local_citations = CitationVerifier::extract_citations(text);
    let local_report =
        CitationVerifier::verify_in_workspace(work_dir, &local_citations, strict_line_symbol_match);
    let total_citations = cited_urls.len() + local_report.total_citations;
    valid_citations += local_report.valid_citations;
    for broken in local_report.broken_citations {
        broken_citations.push(BrokenCitationSummary {
            raw: broken.citation.raw,
            reason: broken.reason,
        });
    }

    // Check contradiction disclosure for cited evidence records with active `contradicts` counterparts.
    let mut contradiction_warnings = Vec::new();
    for &rec_idx in &cited_record_indices {
        let rec = &verified_records[rec_idx];
        let Some(cset) = contradicts_for_record.get(&rec_idx) else {
            continue;
        };
        for contra_ref in cset {
            let lookup = if contra_ref.starts_with("http://") || contra_ref.starts_with("https://")
            {
                canonical_url_match_key(contra_ref)
            } else {
                contra_ref.clone()
            };
            let disclosed = cited_canonical_urls.contains(&lookup)
                || text.contains(contra_ref.as_str())
                || record_by_ref.get(&lookup).is_some_and(|&counter_idx| {
                    let counter = &verified_records[counter_idx];
                    cited_record_indices.contains(&counter_idx)
                        || text.contains(counter.key.as_str())
                        || text.contains(counter.id.as_str())
                        || extract_evidence_urls(counter).iter().any(|u| {
                            cited_canonical_urls.contains(&canonical_url_match_key(u))
                                || text.contains(u.as_str())
                        })
                });
            if !disclosed {
                contradiction_warnings.push(format!(
                    "Cited evidence '{}' ({}) has active contradiction '{}' not disclosed in report",
                    rec.key, rec.id, contra_ref
                ));
            }
        }
    }

    let mut independence_warnings = Vec::new();
    if min_independent_sources_per_key_claim > 0 {
        let verified_sources: Vec<&VerifiedSourceEntry> = sources
            .iter()
            .filter(|s| s.status == "verified" || s.status == "contradicted")
            .collect();
        if !verified_sources.is_empty() {
            let distinct_keys: BTreeSet<&str> = verified_sources
                .iter()
                .map(|s| s.independence_key.as_str())
                .filter(|k| !k.is_empty() && *k != "unknown")
                .collect();
            if distinct_keys.len() < min_independent_sources_per_key_claim {
                independence_warnings.push(format!(
                    "Only {} distinct independent source domain(s) verified (configured minimum: {})",
                    distinct_keys.len(),
                    min_independent_sources_per_key_claim
                ));
            }
        }
    }

    let report_path_str = report_path.map(|p| {
        p.strip_prefix(work_dir)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| p.to_string_lossy().into_owned())
    });

    Ok(ResearchVerificationStatus {
        report_path: report_path_str,
        all_valid: broken_citations.is_empty(),
        total_citations,
        valid_citations,
        sources,
        broken_citations,
        contradiction_warnings,
        independence_warnings,
    })
}

/// Resolves the session research directory and optional existing `report.md` path from Blackboard
/// `research/meta` or `<work_dir>/.qioqio/research/<sanitized_session_id>/`.
pub async fn resolve_research_paths(
    blackboard: &dyn BlackboardStore,
    work_dir: &Path,
    session_id: &SessionId,
) -> (PathBuf, Option<PathBuf>) {
    if let Ok(Some(entry)) = blackboard.read(RESEARCH_META_KEY).await
        && let Some(obj) = entry.value.as_object()
    {
        let report_path = obj
            .get("report_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                let p = PathBuf::from(raw);
                if p.is_absolute() { p } else { work_dir.join(p) }
            });
        let research_dir = obj
            .get("research_dir")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                let p = PathBuf::from(raw);
                if p.is_absolute() { p } else { work_dir.join(p) }
            })
            .or_else(|| report_path.as_deref().and_then(Path::parent).map(Path::to_path_buf))
            .unwrap_or_else(|| session_research_dir(work_dir, session_id.as_str()));
        return (research_dir, report_path);
    }

    let research_dir = session_research_dir(work_dir, session_id.as_str());
    let default_report = research_dir.join("report.md");
    let report_opt = default_report.is_file().then_some(default_report);
    (research_dir, report_opt)
}

/// Atomically writes `<research_dir>/verification_status.json`.
pub fn persist_verification_status(
    research_dir: &Path,
    status: &ResearchVerificationStatus,
) -> CoreResult<PathBuf> {
    fs::create_dir_all(research_dir).map_err(|e| CoreError::Plugin {
        plugin_id: super::types::PLUGIN_ID.to_owned(),
        message: format!(
            "failed to create research dir '{}': {e}",
            research_dir.display()
        ),
    })?;
    let target = research_dir.join("verification_status.json");
    let tmp = research_dir.join(format!(
        ".verification_status.{}.tmp",
        SessionId::new().as_str()
    ));
    let payload = serde_json::to_vec_pretty(status)?;
    fs::write(&tmp, &payload).map_err(|e| CoreError::Plugin {
        plugin_id: super::types::PLUGIN_ID.to_owned(),
        message: format!(
            "failed to write temp verification status '{}': {e}",
            tmp.display()
        ),
    })?;
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        CoreError::Plugin {
            plugin_id: super::types::PLUGIN_ID.to_owned(),
            message: format!(
                "failed to commit verification status '{}': {e}",
                target.display()
            ),
        }
    })?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use qioqio_core::{
        AgentId, DefaultSessionState, EventLog, HarnessPlugin, HookDecision,
        InMemoryBlackboardStore, InMemoryEventLog, PluginContext, SessionState, StopContext,
    };
    use qioqio_tools::web::write_source_snapshot;
    use serde_json::json;

    use crate::m14_frontier_ledger::{
        EvidenceKind, EvidenceProvenance, EvidenceWriteInput, ReopenScope,
        record_evidence_with_provenance,
    };

    use super::*;
    use crate::m08_clean_critic::{CleanCriticConfig, CleanCriticPlugin};

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "qioqio_m08_ledger_{label}_{}_{}",
                std::process::id(),
                SessionId::new()
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn m08_catches_hallucinated_url_triggers_retry_and_exhaustion_never_deadlocks() {
        let tmp = TempDirGuard::new("hallucinated");
        let sid = SessionId::new();
        let bb = Arc::new(InMemoryBlackboardStore::new());
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            sid.clone(),
            Arc::clone(&log),
            Default::default(),
            Vec::new(),
        ));
        let agent = AgentId::from_string("researcher");

        // Persist one genuine source snapshot.
        let snap = write_source_snapshot(
            &tmp.0,
            sid.as_str(),
            "https://docs.rs/tokio/latest/tokio/",
            "https://docs.rs/tokio/latest/tokio/",
            "Tokio Docs",
            "api",
            "# Tokio\nLine 2: Async runtime in Rust.\nLine 3: Work-stealing scheduler.\n",
            None,
        )
        .unwrap();

        let cfg = CleanCriticConfig {
            verify_on_stop: true,
            verify_citations_on_stop: true,
            verify_external_citations_against_ledger: true,
            min_independent_sources_per_key_claim: 1,
            ..CleanCriticConfig::default()
        };
        let critic = CleanCriticPlugin::new(cfg, Vec::new());
        let plugin_ctx = PluginContext {
            session_id: sid.clone(),
            agent_id: agent.clone(),
            executor_kind: qioqio_core::ExecutorKind::Native,
            workspace_root: tmp.0.clone(),
            work_dir: tmp.0.clone(),
            session,
            event_log: log,
            blackboard: Arc::clone(&bb) as Arc<dyn BlackboardStore>,
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };

        let snap_rel = snap
            .markdown_path
            .strip_prefix(&tmp.0)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");

        // 1. Report cites one real URL + one fabricated URL -> Retry on attempt 0 (< max 2).
        let bad_report = format!(
            "## 已核实结论\n- Real [1](https://docs.rs/tokio/latest/tokio/) ({snap_rel}:2-3)\n- Ghost [2](https://fabricated.example.invalid/ghost-paper)\n"
        );
        let research_dir = session_research_dir(&tmp.0, sid.as_str());
        fs::create_dir_all(&research_dir).unwrap();
        let report_path = research_dir.join("report.md");
        fs::write(&report_path, &bad_report).unwrap();

        let stop_attempt_0 = StopContext {
            stop_retry_count: 0,
            max_stop_retries: 2,
            last_response: Some("Done".to_owned()),
            last_head_event_id: None,
            work_dir: tmp.0.clone(),
            diagnostics: Vec::new(),
        };
        let dec0 = critic.on_stop(&plugin_ctx, &stop_attempt_0).await.unwrap();
        match dec0 {
            HookDecision::Retry { feedback } => {
                assert!(
                    feedback.contains("https://fabricated.example.invalid/ghost-paper"),
                    "Retry feedback must name exact hallucinated URL: {feedback}"
                );
            }
            other => panic!("expected Retry for hallucinated URL, got {other:?}"),
        }

        let status_file = research_dir.join("verification_status.json");
        let saved: ResearchVerificationStatus =
            serde_json::from_str(&fs::read_to_string(&status_file).unwrap()).unwrap();
        assert!(!saved.all_valid);
        assert_eq!(saved.broken_citations.len(), 1);
        assert_eq!(
            saved.broken_citations[0].raw,
            "https://fabricated.example.invalid/ghost-paper"
        );
        assert!(
            saved
                .sources
                .iter()
                .any(|s| s.url == "https://fabricated.example.invalid/ghost-paper"
                    && s.status == "unverified")
        );

        // 2. When retries are exhausted (`stop_retry_count == max_stop_retries`), allow clean stop
        //    while keeping `status: "unverified"` persisted in `verification_status.json`.
        let stop_exhausted = StopContext {
            stop_retry_count: 2,
            max_stop_retries: 2,
            last_response: Some("Done".to_owned()),
            last_head_event_id: None,
            work_dir: tmp.0.clone(),
            diagnostics: Vec::new(),
        };
        let dec_exhausted = critic.on_stop(&plugin_ctx, &stop_exhausted).await.unwrap();
        assert!(
            matches!(dec_exhausted, HookDecision::Continue),
            "exhausted retries must allow clean stop without deadlocking, got {dec_exhausted:?}"
        );
        let bb_entry = bb.read(RESEARCH_VERIFICATION_KEY).await.unwrap().unwrap();
        assert_eq!(bb_entry.value["all_valid"], json!(false));
    }

    #[tokio::test]
    async fn m08_verifies_ledger_urls_snapshot_lines_and_contradicts_badges() {
        let tmp = TempDirGuard::new("valid_contradict");
        let sid = SessionId::new();
        let bb = Arc::new(InMemoryBlackboardStore::new());
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            sid.clone(),
            Arc::clone(&log),
            Default::default(),
            Vec::new(),
        ));
        let agent = AgentId::from_string("researcher");

        let snap_a = write_source_snapshot(
            &tmp.0,
            sid.as_str(),
            "https://bench-a.org/report/2026",
            "https://bench-a.org/report/2026",
            "Benchmark A",
            "api",
            "# Benchmark A\nClaim: Throughput is 100k RPS.\n",
            None,
        )
        .unwrap();
        let snap_b = write_source_snapshot(
            &tmp.0,
            sid.as_str(),
            "https://bench-b.edu/audit/2026",
            "https://bench-b.edu/audit/2026",
            "Benchmark B",
            "local_fetch",
            "# Benchmark B\nCounter-claim: Real-world throughput is 62k RPS under TLS.\n",
            None,
        )
        .unwrap();

        let rel_a = snap_a
            .markdown_path
            .strip_prefix(&tmp.0)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let rel_b = snap_b
            .markdown_path
            .strip_prefix(&tmp.0)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");

        let rec_a = record_evidence_with_provenance(
            bb.as_ref(),
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::VerifiedFact,
                key: "claim/throughput_a".to_owned(),
                target_surface: Some("https://bench-a.org/report/2026".to_owned()),
                value: json!({"rps": 100_000}),
                evidence_event_id: "ev-a".to_owned(),
                spill_path: None,
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::None,
                author: agent.clone(),
            },
            Some(EvidenceProvenance {
                source_locator: Some("https://bench-a.org/report/2026".to_owned()),
                snapshot_locator: Some(format!("{rel_a}:2")),
                independence_key: Some("bench-a.org".to_owned()),
                channel: Some("api".to_owned()),
                verbatim_excerpt: Some("Throughput is 100k RPS.".to_owned()),
                corroborates: Vec::new(),
                contradicts: vec!["claim/throughput_b".to_owned()],
            }),
        )
        .await
        .unwrap();

        let _rec_b = record_evidence_with_provenance(
            bb.as_ref(),
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::VerifiedFact,
                key: "claim/throughput_b".to_owned(),
                target_surface: Some("https://bench-b.edu/audit/2026".to_owned()),
                value: json!({"rps": 62_000}),
                evidence_event_id: "ev-b".to_owned(),
                spill_path: None,
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::None,
                author: agent.clone(),
            },
            Some(EvidenceProvenance {
                source_locator: Some("https://bench-b.edu/audit/2026".to_owned()),
                snapshot_locator: Some(format!("{rel_b}:2")),
                independence_key: Some("bench-b.edu".to_owned()),
                channel: Some("local_fetch".to_owned()),
                verbatim_excerpt: Some("Real-world throughput is 62k RPS under TLS.".to_owned()),
                corroborates: Vec::new(),
                contradicts: vec![rec_a.record.id.clone()],
            }),
        )
        .await
        .unwrap();

        let research_dir = session_research_dir(&tmp.0, sid.as_str());
        fs::create_dir_all(&research_dir).unwrap();
        let report_md = format!(
            "## 已核实结论\n- Source A [1](https://bench-a.org/report/2026/#results) ({rel_a}:2)\n## 推导与争议\n- Contradicted by Source B [2](https://bench-b.edu/audit/2026) ({rel_b}:2)\n"
        );
        fs::write(research_dir.join("report.md"), &report_md).unwrap();

        let critic = CleanCriticPlugin::new(
            CleanCriticConfig {
                verify_on_stop: true,
                verify_citations_on_stop: true,
                verify_external_citations_against_ledger: true,
                min_independent_sources_per_key_claim: 2,
                ..CleanCriticConfig::default()
            },
            Vec::new(),
        );
        let plugin_ctx = PluginContext {
            session_id: sid.clone(),
            agent_id: agent,
            executor_kind: qioqio_core::ExecutorKind::Native,
            workspace_root: tmp.0.clone(),
            work_dir: tmp.0.clone(),
            session,
            event_log: log,
            blackboard: Arc::clone(&bb) as Arc<dyn BlackboardStore>,
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let stop_ctx = StopContext {
            stop_retry_count: 0,
            max_stop_retries: 2,
            last_response: Some("Compiled report.md".to_owned()),
            last_head_event_id: None,
            work_dir: tmp.0.clone(),
            diagnostics: Vec::new(),
        };
        let dec = critic.on_stop(&plugin_ctx, &stop_ctx).await.unwrap();
        assert!(matches!(dec, HookDecision::Continue), "got {dec:?}");

        let status: ResearchVerificationStatus = serde_json::from_str(
            &fs::read_to_string(research_dir.join("verification_status.json")).unwrap(),
        )
        .unwrap();
        assert!(status.all_valid);
        assert_eq!(status.total_citations, 4); // 2 URLs + 2 local snapshot file:line anchors
        assert_eq!(status.valid_citations, 4);
        assert!(status.broken_citations.is_empty());
        assert!(status.contradiction_warnings.is_empty());
        assert!(status.independence_warnings.is_empty());
        assert_eq!(status.sources.len(), 2);
        assert_eq!(status.sources[0].status, "contradicted");
        assert!(!status.sources[0].contradicts.is_empty());
        assert_eq!(status.sources[1].status, "contradicted");
    }
}
