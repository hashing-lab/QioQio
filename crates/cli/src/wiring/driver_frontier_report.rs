//! Final deliverable report synthesis for `FrontierDriver` when
//! `FinalSynthesisMode::DeliverableReport` is configured.
//!
//! Feeds the **complete** `EvidenceRecord` ledger (including `provenance`, `independence_key`,
//! `contradicts`, and local snapshot anchors — immune to `M05` message compaction) plus persisted
//! source snapshot metadata into ONE high-budget tool-less LLM synthesis pass, atomically writes
//! `<work_dir>/.qioqio/research/<sanitized_session_id>/report.md`, and publishes `research/meta`
//! onto Blackboard + SessionState.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, ChatMessage,
    EventEnvelope, EventPayload, ExecutionContext, ExecutorKind, LlmRequest, ReasoningEffort,
    SessionId, TokenUsage,
};
use qioqio_plugins::m08_clean_critic::RESEARCH_META_KEY;
use qioqio_plugins::m14_frontier_ledger::{
    EvidenceRecord, FrontierMatrix, FrontierSummary, ProtocolInvariant,
    SurfaceCanonicalizationMode, canonicalize_surface_key_with_mode, emit_m14_ledger_log,
    load_active_evidence, load_protocol_invariants,
};
use qioqio_tools::web::{
    SourceSnapshotMeta, extract_independence_key, session_research_dir, session_sources_dir,
};
use serde_json::{Value, json};

use super::{FrontierDriver, FrontierDriverTelemetry};

const DEFAULT_REPORT_TEMPLATE_PATH: &str = ".qioqio/research/report.md";

#[derive(Clone, Debug)]
struct DossierSource {
    index: usize,
    url: String,
    title: String,
    independence_key: String,
    channel: String,
    snapshot_locator: Option<String>,
    fetched_at_utc: Option<String>,
}

fn canonical_source_key(url: &str) -> String {
    canonicalize_surface_key_with_mode(url.trim(), SurfaceCanonicalizationMode::ExactDocumentUri)
        .trim_end_matches('/')
        .to_owned()
}

fn load_session_snapshot_metas(
    work_dir: &Path,
    session_id: &SessionId,
) -> Vec<(SourceSnapshotMeta, String)> {
    let primary = session_sources_dir(work_dir, session_id.as_str());
    let mut out = read_meta_dir(&primary, work_dir);
    if !out.is_empty() {
        return out;
    }
    let root = work_dir.join(".qioqio").join("research");
    let Ok(entries) = fs::read_dir(&root) else {
        return out;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        let sdir = dir.join("sources");
        if sdir.is_dir() {
            out.extend(read_meta_dir(&sdir, work_dir));
        }
    }
    out
}

fn read_meta_dir(sources_dir: &Path, work_dir: &Path) -> Vec<(SourceSnapshotMeta, String)> {
    let Ok(entries) = fs::read_dir(sources_dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".meta.json"))
        })
        .collect();
    paths.sort();

    let mut out = Vec::new();
    for path in paths {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<SourceSnapshotMeta>(&raw) else {
            continue;
        };
        let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let stem = fname.trim_end_matches(".meta.json");
        let md_path = sources_dir.join(format!("{stem}.md"));
        let rel = md_path
            .strip_prefix(work_dir)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| md_path.to_string_lossy().into_owned());
        out.push((meta, rel));
    }
    out
}

fn extract_primary_locator(rec: &EvidenceRecord) -> Option<String> {
    if let Some(loc) = rec
        .provenance
        .as_ref()
        .and_then(|p| p.source_locator.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(loc.to_owned());
    }
    if let Some(surf) = rec
        .target_surface
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
    {
        return Some(surf.to_owned());
    }
    if let Value::Object(map) = &rec.value {
        for field in ["url", "source_url", "source_locator"] {
            if let Some(s) = map
                .get(field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s.to_owned());
            }
        }
    }
    None
}

fn build_authoritative_dossier(
    evidence: &[EvidenceRecord],
    snapshots: &[(SourceSnapshotMeta, String)],
) -> (Vec<DossierSource>, BTreeMap<String, usize>) {
    let mut sources: Vec<DossierSource> = Vec::new();
    let mut index_by_canon: BTreeMap<String, usize> = BTreeMap::new();
    let mut snap_by_canon: BTreeMap<String, &(SourceSnapshotMeta, String)> = BTreeMap::new();
    for item in snapshots {
        let req_k = canonical_source_key(&item.0.requested_url);
        if !req_k.is_empty() {
            snap_by_canon.entry(req_k).or_insert(item);
        }
        let fin_k = canonical_source_key(&item.0.final_url);
        if !fin_k.is_empty() {
            snap_by_canon.insert(fin_k, item);
        }
    }

    for rec in evidence {
        let Some(locator) = extract_primary_locator(rec) else {
            continue;
        };
        let canon = canonical_source_key(&locator);
        if canon.is_empty() || index_by_canon.contains_key(&canon) {
            continue;
        }
        let snap = snap_by_canon.get(&canon).copied();
        let prov = rec.provenance.as_ref();
        let idx = sources.len() + 1;
        let url = snap
            .map(|(m, _)| m.final_url.clone())
            .unwrap_or(locator.clone());
        let title = snap
            .map(|(m, _)| m.title.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| rec.key.clone());
        let independence_key = prov
            .and_then(|p| p.independence_key.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| snap.map(|(m, _)| m.independence_key.clone()))
            .unwrap_or_else(|| extract_independence_key(&url));
        let channel = prov
            .and_then(|p| p.channel.clone())
            .or_else(|| snap.map(|(m, _)| m.channel.clone()))
            .unwrap_or_else(|| "ledger".to_owned());
        let snapshot_locator = prov
            .and_then(|p| p.snapshot_locator.clone())
            .or_else(|| snap.map(|(_, rel)| rel.clone()));
        let fetched_at_utc = snap
            .map(|(m, _)| m.fetched_at_utc.clone())
            .or_else(|| Some(rec.recorded_at.to_rfc3339()));
        sources.push(DossierSource {
            index: idx,
            url,
            title,
            independence_key,
            channel,
            snapshot_locator,
            fetched_at_utc,
        });
        index_by_canon.insert(canon, idx);
    }

    for (meta, rel) in snapshots {
        let canon = canonical_source_key(&meta.final_url);
        if canon.is_empty() || index_by_canon.contains_key(&canon) {
            continue;
        }
        let idx = sources.len() + 1;
        sources.push(DossierSource {
            index: idx,
            url: meta.final_url.clone(),
            title: if meta.title.trim().is_empty() {
                meta.final_url.clone()
            } else {
                meta.title.clone()
            },
            independence_key: meta.independence_key.clone(),
            channel: meta.channel.clone(),
            snapshot_locator: Some(rel.clone()),
            fetched_at_utc: Some(meta.fetched_at_utc.clone()),
        });
        index_by_canon.insert(canon, idx);
    }

    (sources, index_by_canon)
}

fn render_deliverable_synthesis_prompt(
    goal_prompt: &str,
    summary: &FrontierSummary,
    evidence: &[EvidenceRecord],
    invariants: &[ProtocolInvariant],
    sources: &[DossierSource],
    index_by_canon: &BTreeMap<String, usize>,
    last_synth_summary: Option<&str>,
) -> String {
    let mut lines = Vec::new();
    lines.push("You are compiling the final Deliverable Research Report from an authoritative, complete M14 EvidenceRecord ledger.".to_owned());
    lines.push("STRICT RULES:".to_owned());
    lines.push("1. Output clean Markdown ONLY (no tool calls, no JSON wrapper).".to_owned());
    lines.push("2. Cite ONLY URLs and local snapshot anchors present in the Authoritative Sources & Evidence Ledger below using inline `[n]` citations. NEVER invent or alter URLs.".to_owned());
    lines.push("3. Include these exact sections: `## 执行摘要`, `## 已核实结论`, `## 推导与争议`, `## 未决局限`, `## 参考来源`.".to_owned());
    lines.push("4. Explicitly preserve and compare EVERY evidence conflict (`contradicts`) in `## 推导与争议` without silently dropping dissenting sources.".to_owned());
    lines.push(String::new());
    lines.push(format!("## Research Goal\n{}", goal_prompt.trim()));
    lines.push(format!(
        "## Coverage Summary\ncovered={}/{} | verified={} | scoped_tried={} | hard_closed={} | total_evidence={}",
        summary.covered, summary.total, summary.verified, summary.scoped_tried, summary.hard_closed, evidence.len()
    ));

    if let Some(prev) = last_synth_summary.filter(|s| !s.trim().is_empty()) {
        lines.push(format!("## Prior Incremental Synthesis Context\n{}", prev.trim()));
    }

    if !invariants.is_empty() {
        lines.push("## Verified Constraints / Invariants".to_owned());
        for inv in invariants {
            lines.push(format!("- {}: {}", inv.key, inv.rule));
        }
    }

    lines.push("## Authoritative Numbered Sources".to_owned());
    if sources.is_empty() {
        lines.push("(No external URL sources persisted in ledger)".to_owned());
    } else {
        for src in sources {
            let snap = src
                .snapshot_locator
                .as_deref()
                .map(|s| format!(" | snapshot={s}"))
                .unwrap_or_default();
            let ts = src
                .fetched_at_utc
                .as_deref()
                .map(|t| format!(" | fetched={t}"))
                .unwrap_or_default();
            lines.push(format!(
                "[{}] {} — {} (independence_key={}, channel={}{}{})",
                src.index, src.title, src.url, src.independence_key, src.channel, snap, ts
            ));
        }
    }

    lines.push("## Complete Evidence Ledger (All Active Records)".to_owned());
    if evidence.is_empty() {
        lines.push("(No evidence records captured)".to_owned());
    } else {
        for rec in evidence {
            let val_s = serde_json::to_string(&rec.value).unwrap_or_else(|_| "null".to_owned());
            let cite_tag = extract_primary_locator(rec)
                .and_then(|u| index_by_canon.get(&canonical_source_key(&u)).copied())
                .map(|n| format!(" [{n}]"))
                .unwrap_or_default();
            let mut meta_parts = vec![format!("ev={}", rec.evidence_event_id)];
            if let Some(prov) = &rec.provenance {
                if let Some(loc) = &prov.source_locator {
                    meta_parts.push(format!("source={loc}"));
                }
                if let Some(snap) = &prov.snapshot_locator {
                    meta_parts.push(format!("snapshot={snap}"));
                }
                if let Some(ik) = &prov.independence_key {
                    meta_parts.push(format!("independence_key={ik}"));
                }
                if let Some(ch) = &prov.channel {
                    meta_parts.push(format!("channel={ch}"));
                }
                if !prov.corroborates.is_empty() {
                    meta_parts.push(format!("corroborates=[{}]", prov.corroborates.join(", ")));
                }
                if !prov.contradicts.is_empty() {
                    meta_parts.push(format!("contradicts=[{}]", prov.contradicts.join(", ")));
                }
                if let Some(ex) = &prov.verbatim_excerpt {
                    meta_parts.push(format!("excerpt=\"{}\"", ex.replace('\n', " ")));
                }
            } else if let Some(sp) = &rec.spill_path {
                meta_parts.push(format!("spill={sp}"));
            }
            lines.push(format!(
                "- ({}) `{}` [id={}]{}: {} | {}",
                rec.kind.as_str(),
                rec.key,
                rec.id,
                cite_tag,
                val_s,
                meta_parts.join("; ")
            ));
        }
    }

    lines.join("\n")
}

fn render_deterministic_fallback_report(
    goal_prompt: &str,
    summary: &FrontierSummary,
    evidence: &[EvidenceRecord],
    sources: &[DossierSource],
    index_by_canon: &BTreeMap<String, usize>,
) -> String {
    let mut out = Vec::new();
    out.push(format!("# Research Report: {}", goal_prompt.trim()));
    out.push(String::new());
    out.push("## 执行摘要".to_owned());
    out.push(format!(
        "Compiled deterministically from {} verified ledger evidence record(s) across {} unique source(s) (frontier coverage: {}/{}).",
        evidence.len(),
        sources.len(),
        summary.covered,
        summary.total
    ));
    out.push(String::new());
    out.push("## 已核实结论".to_owned());
    if evidence.is_empty() {
        out.push("- No verified evidence records were persisted during this campaign.".to_owned());
    } else {
        for rec in evidence {
            let cite = extract_primary_locator(rec)
                .and_then(|u| index_by_canon.get(&canonical_source_key(&u)).copied())
                .map(|n| format!(" [{n}]"))
                .unwrap_or_default();
            let snap = rec
                .provenance
                .as_ref()
                .and_then(|p| p.snapshot_locator.as_deref())
                .map(|s| format!(" (`{s}`)"))
                .unwrap_or_default();
            let detail = match &rec.value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            out.push(format!("- **{}**{}{}: {}", rec.key, cite, snap, detail));
        }
    }
    out.push(String::new());
    out.push("## 推导与争议".to_owned());
    let conflicted: Vec<&EvidenceRecord> = evidence
        .iter()
        .filter(|r| {
            r.provenance
                .as_ref()
                .is_some_and(|p| !p.contradicts.is_empty())
        })
        .collect();
    if conflicted.is_empty() {
        out.push("- No conflicting evidence records were flagged in the ledger.".to_owned());
    } else {
        for rec in conflicted {
            let contras = rec
                .provenance
                .as_ref()
                .map(|p| p.contradicts.join(", "))
                .unwrap_or_default();
            out.push(format!(
                "- `{}` (`{}`) contradicts: {}",
                rec.key, rec.id, contras
            ));
        }
    }
    out.push(String::new());
    out.push("## 未决局限".to_owned());
    out.push(format!(
        "- Remaining high-priority frontier cells: {}; uncovered cells: {}.",
        summary.high_priority_remaining, summary.uncovered
    ));
    out.push(String::new());
    out.push("## 参考来源".to_owned());
    for src in sources {
        let snap = src
            .snapshot_locator
            .as_deref()
            .map(|s| format!(" (`{s}`)"))
            .unwrap_or_default();
        out.push(format!(
            "- [{}] [{}]({}) — `{}` ({}){}",
            src.index, src.title, src.url, src.independence_key, src.channel, snap
        ));
    }
    out.join("\n")
}

fn resolve_report_output_paths(
    driver: &FrontierDriver,
    base_ctx: &ExecutionContext,
) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let research_dir =
        session_research_dir(&base_ctx.work_dir, base_ctx.session_id.as_str());
    let sources_dir = research_dir.join("sources");
    let verification_path = research_dir.join("verification_status.json");
    let report_path = match driver.config().deliverable_report_path.as_deref() {
        Some(custom)
            if custom != Path::new(DEFAULT_REPORT_TEMPLATE_PATH)
                && !custom.as_os_str().is_empty() =>
        {
            if custom.is_absolute() {
                custom.to_path_buf()
            } else {
                base_ctx.work_dir.join(custom)
            }
        }
        _ => research_dir.join("report.md"),
    };
    (research_dir, report_path, sources_dir, verification_path)
}

fn write_file_atomic(target: &Path, content: &str) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create parent dir for '{}'", target.display()))?;
    }
    let tmp_name = format!(
        ".{}.{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("report.md"),
        SessionId::new().as_str()
    );
    let tmp_path = target.with_file_name(tmp_name);
    fs::write(&tmp_path, content.as_bytes())
        .with_context(|| format!("write temp report '{}'", tmp_path.display()))?;
    fs::rename(&tmp_path, target).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        anyhow::anyhow!("commit report '{}': {e}", target.display())
    })
}

fn extract_executive_summary_excerpt(markdown: &str) -> String {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut in_exec = false;
    let mut buf = Vec::new();
    for line in &lines {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") {
            if in_exec {
                break;
            }
            if trimmed.contains("执行摘要")
                || trimmed.to_ascii_lowercase().contains("executive summary")
            {
                in_exec = true;
                continue;
            }
        } else if in_exec && !trimmed.is_empty() {
            buf.push(*line);
        }
    }
    let raw = if !buf.is_empty() {
        buf.join("\n")
    } else {
        markdown.trim().to_owned()
    };
    let clipped: String = raw.chars().take(900).collect();
    if raw.chars().count() > 900 {
        format!("{clipped}...")
    } else {
        clipped
    }
}

/// Runs ONE high-budget deliverable synthesis pass fed with the complete `EvidenceRecord` ledger,
/// atomically writes `report.md`, persists `research/meta` on Blackboard + SessionState, and
/// returns a concise Executive Summary + report metadata string.
pub(super) async fn run_deliverable_report_synthesis(
    driver: &FrontierDriver,
    goal_prompt: &str,
    base_ctx: &ExecutionContext,
    telemetry: &mut FrontierDriverTelemetry,
    total_usage: &mut TokenUsage,
    total_steps: &mut usize,
    last_synth_summary: Option<&str>,
) -> Result<String> {
    let summary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
    let evidence = load_active_evidence(base_ctx.blackboard.as_ref()).await?;
    let invariants = load_protocol_invariants(base_ctx.blackboard.as_ref())
        .await
        .unwrap_or_default();
    let snapshots = load_session_snapshot_metas(&base_ctx.work_dir, &base_ctx.session_id);
    let (sources, index_by_canon) = build_authoritative_dossier(&evidence, &snapshots);

    let prompt = render_deliverable_synthesis_prompt(
        goal_prompt,
        &summary,
        &evidence,
        &invariants,
        &sources,
        &index_by_canon,
        last_synth_summary,
    );

    let req = LlmRequest {
        model: driver.config().synthesizer_model.clone(),
        static_system_prefix: driver.effective_synthesizer_prefix().to_owned(),
        messages: vec![ChatMessage::user(prompt)],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: driver
            .config()
            .synthesizer_effort
            .or(Some(ReasoningEffort::High)),
        cache_hint: None,
        temperature: None,
        max_tokens: None,
        timeout_ms: Some(
            driver
                .config()
                .synthesizer_final_timeout_secs
                .max(30)
                .saturating_mul(1000),
        ),
    };

    let timeout_dur = Duration::from_secs(driver.config().synthesizer_final_timeout_secs.max(30));
    let synth_res = tokio::time::timeout(timeout_dur, driver.synthesizer_llm().complete(req)).await;
    telemetry.synthesizer_invocations = telemetry.synthesizer_invocations.saturating_add(1);
    *total_steps = total_steps.saturating_add(1);

    let report_markdown = match synth_res {
        Ok(Ok(resp)) => {
            total_usage.accumulate(&resp.usage);
            let trimmed = resp.content.trim();
            if trimmed.is_empty() {
                render_deterministic_fallback_report(
                    goal_prompt,
                    &summary,
                    &evidence,
                    &sources,
                    &index_by_canon,
                )
            } else {
                trimmed.to_owned()
            }
        }
        Ok(Err(err)) => {
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &base_ctx.agent_id,
                "frontier_deliverable_report",
                format!("deliverable synthesis LLM error (using deterministic fallback): {err}"),
                Vec::new(),
            )
            .await;
            render_deterministic_fallback_report(
                goal_prompt,
                &summary,
                &evidence,
                &sources,
                &index_by_canon,
            )
        }
        Err(_) => {
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &base_ctx.agent_id,
                "frontier_deliverable_report",
                "deliverable synthesis timed out (using deterministic fallback)".to_owned(),
                Vec::new(),
            )
            .await;
            render_deterministic_fallback_report(
                goal_prompt,
                &summary,
                &evidence,
                &sources,
                &index_by_canon,
            )
        }
    };

    let (research_dir, report_path, sources_dir, verification_path) =
        resolve_report_output_paths(driver, base_ctx);
    write_file_atomic(&report_path, &report_markdown)?;

    let to_rel_or_abs = |p: &Path| -> String {
        p.strip_prefix(&base_ctx.work_dir)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| p.to_string_lossy().into_owned())
    };
    let meta_val = json!({
        "research_dir": to_rel_or_abs(&research_dir),
        "report_path": to_rel_or_abs(&report_path),
        "sources_dir": to_rel_or_abs(&sources_dir),
        "verification_path": to_rel_or_abs(&verification_path),
        "session_id": base_ctx.session_id.as_str(),
        "evidence_count": evidence.len(),
        "source_count": sources.len(),
        "updated_at": Utc::now().to_rfc3339(),
    });
    let synth_agent = AgentId::from_string("frontier-deliverable-synthesizer");
    base_ctx
        .blackboard
        .write(BlackboardEntry::new(
            RESEARCH_META_KEY,
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            meta_val,
            synth_agent.clone(),
        ))
        .await?;
    let _ = base_ctx
        .session
        .append_event(EventEnvelope::new(
            None,
            synth_agent,
            ExecutorKind::Native,
            EventPayload::BlackboardMutation {
                op: BlackboardOp::Write,
                key: RESEARCH_META_KEY.to_owned(),
                layer: BlackboardLayer::Core,
                author: base_ctx.agent_id.clone(),
            },
        ))
        .await;

    let distinct_domains: BTreeSet<&str> = sources
        .iter()
        .map(|s| s.independence_key.as_str())
        .filter(|k| !k.is_empty() && *k != "unknown")
        .collect();
    let exec_excerpt = extract_executive_summary_excerpt(&report_markdown);
    Ok(format!(
        "{exec_excerpt}\n\n---\n[DeliverableReport | scenario={} | waves={} | covered={}/{} | evidence={} | sources={} ({} independent) | report_path={}]",
        driver.config().scenario_id,
        telemetry.waves_executed,
        summary.covered,
        summary.total,
        evidence.len(),
        sources.len(),
        distinct_domains.len(),
        to_rel_or_abs(&report_path),
    ))
}
