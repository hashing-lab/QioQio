//! Deterministic multi-episode trace aggregator & resource consolidator (0 LLM tokens).
//!
//! Scans archived episode trees (`events.jsonl`, `llm_trace.jsonl`, `stderr.log`,
//! `replay_bundle/`, `solved_notes/`) and synthesizes compact, domain-agnostic signals:
//! (a) Zero-hit local search / KB gap inventory (`kb_gaps.md`)
//! (b) Reusable verified script & environment asset index (`reusable_assets.md`)
//! (c) Runtime telemetry & configuration tuning digest (`tuning_recommendations.md`)
//! (d) Structured episode summaries fed to the Async AI Reflector.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Result;
use qioqio_core::{EventEnvelope, EventPayload};
use serde::{Deserialize, Serialize};

use crate::interactive::distill::extract_latest_verified_recovery;
use crate::policy::SecretRedactor;
use super::imprint_sim::{CorpusEpisodeSpec, ImprintSimReport};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ZeroHitSearchGap {
    pub command_preview: String,
    pub count: usize,
    pub episodes: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReusableAssetEntry {
    pub episode_id: String,
    pub kind: String,
    pub relative_path: String,
    pub preview: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RuntimeTelemetryDigest {
    pub total_llm_calls: usize,
    pub worker_calls: usize,
    pub synthesizer_calls: usize,
    pub synthesizer_avg_secs: f64,
    pub worker_cold_rc_max: usize,
    pub salvages_by_tier: BTreeMap<String, usize>,
    pub salvages_by_trigger: BTreeMap<String, usize>,
    pub spin_scores_over_half: usize,
    pub max_spin_score_pct: u32,
    pub unregistered_tool_calls: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EpisodeDigest {
    pub episode_id: String,
    pub total_tool_calls: usize,
    pub tool_errors: usize,
    pub has_verified_recovery: bool,
    pub top_tools: BTreeMap<String, usize>,
    pub repeated_error_samples: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CorpusDigest {
    pub corpus_root: String,
    pub episode_count: usize,
    pub episodes: Vec<EpisodeDigest>,
    pub zero_hit_searches: Vec<ZeroHitSearchGap>,
    pub reusable_assets: Vec<ReusableAssetEntry>,
    pub runtime_telemetry: RuntimeTelemetryDigest,
    pub baseline_imprint_sim: ImprintSimReport,
}

fn compact_line(raw: &str, max_chars: usize) -> String {
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = joined.chars().take(max_chars).collect();
    if joined.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

fn looks_like_search_command(cmd: &str) -> bool {
    let low = cmd.to_ascii_lowercase();
    (low.contains("rg ") || low.contains("grep ") || low.contains("ag ") || low.contains("find "))
        && (low.contains('/') || low.contains(" -i") || low.contains(" -l"))
}

fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for nc in chars.by_ref() {
                if nc.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Builds a complete deterministic digest across `episodes` with zero LLM calls.
pub fn build_corpus_digest(
    corpus_root: &Path,
    episodes: &[CorpusEpisodeSpec],
    baseline_imprint_sim: ImprintSimReport,
) -> Result<CorpusDigest> {
    let redactor = SecretRedactor::from_profile(&qioqio_profiles::ProfileConfig::default(), Vec::new());
    let mut ep_digests = Vec::with_capacity(episodes.len());
    let mut zero_hits: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    let mut assets = Vec::new();
    let mut telemetry = RuntimeTelemetryDigest::default();
    let mut synth_dur_sum_ms: u64 = 0;

    for ep in episodes {
        let raw_events = std::fs::read_to_string(&ep.events_path).unwrap_or_default();
        let mut parsed: Vec<EventEnvelope> = Vec::new();
        for line in raw_events.lines() {
            if let Ok(env) = serde_json::from_str::<EventEnvelope>(line.trim()) {
                parsed.push(env);
            }
        }

        let mut call_cmds: BTreeMap<String, String> = BTreeMap::new();
        let mut top_tools: BTreeMap<String, usize> = BTreeMap::new();
        let mut total_tool_calls = 0usize;
        let mut tool_errors = 0usize;
        let mut err_samples = Vec::new();

        for ev in &parsed {
            match &ev.payload {
                EventPayload::ToolCall {
                    call_id,
                    tool_name,
                    arguments,
                } => {
                    total_tool_calls += 1;
                    *top_tools.entry(tool_name.clone()).or_insert(0) += 1;
                    if let Some(cmd) = arguments.get("command").and_then(|v| v.as_str()) {
                        call_cmds.insert(call_id.as_str().to_owned(), cmd.to_owned());
                    }
                }
                EventPayload::ToolResult {
                    call_id, output, ..
                } => {
                    let exit_code = output
                        .metadata
                        .get("exit_code")
                        .and_then(serde_json::Value::as_i64)
                        .map(|c| c as i32);
                    if output.is_error {
                        tool_errors += 1;
                        if err_samples.len() < 4 {
                            err_samples.push(redactor.redact_str(&compact_line(&output.content, 120)));
                        }
                    }
                    if let Some(cmd) = call_cmds.remove(call_id.as_str())
                        && looks_like_search_command(&cmd)
                        && (exit_code == Some(1) || output.content.trim().is_empty())
                    {
                        let key = redactor.redact_str(&compact_line(&cmd, 110));
                        let entry = zero_hits.entry(key).or_insert_with(|| (0, Vec::new()));
                        entry.0 += 1;
                        if !entry.1.contains(&ep.episode_id_string()) && entry.1.len() < 5 {
                            entry.1.push(ep.episode_id_string());
                        }
                    }
                }
                _ => {}
            }
        }

        let has_verified_recovery = extract_latest_verified_recovery(&parsed, None).is_some();
        ep_digests.push(EpisodeDigest {
            episode_id: ep.id.clone(),
            total_tool_calls,
            tool_errors,
            has_verified_recovery,
            top_tools,
            repeated_error_samples: err_samples,
        });

        // Inspect sibling `llm_trace.jsonl`, `stderr.log`, and reusable scripts/notes.
        let session_dir = ep.events_path.parent().unwrap_or_else(|| Path::new("."));
        let round_dir = session_dir.parent().unwrap_or(session_dir);
        let trace_in_session = session_dir.join("llm_trace.jsonl");
        if trace_in_session.is_file() {
            scan_llm_trace(&trace_in_session, &mut telemetry, &mut synth_dur_sum_ms);
        } else {
            scan_llm_trace(&round_dir.join("llm_trace.jsonl"), &mut telemetry, &mut synth_dur_sum_ms);
        }
        scan_stderr_log(&round_dir.join("stderr.log"), &mut telemetry);
        collect_reusable_assets(&ep.id, round_dir, &redactor, &mut assets);
    }

    if telemetry.synthesizer_calls > 0 {
        telemetry.synthesizer_avg_secs =
            (synth_dur_sum_ms as f64 / telemetry.synthesizer_calls as f64) / 1000.0;
    }

    // Also scan top-level `solved_notes/` or `replay_bundle/` if present under corpus_root.
    collect_corpus_top_level_assets(corpus_root, &redactor, &mut assets);

    let mut zero_hit_searches: Vec<ZeroHitSearchGap> = zero_hits
        .into_iter()
        .map(|(command_preview, (count, episodes))| ZeroHitSearchGap {
            command_preview,
            count,
            episodes,
        })
        .collect();
    zero_hit_searches.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.command_preview.cmp(&b.command_preview)));
    zero_hit_searches.truncate(24);
    assets.truncate(40);

    Ok(CorpusDigest {
        corpus_root: corpus_root.display().to_string(),
        episode_count: episodes.len(),
        episodes: ep_digests,
        zero_hit_searches,
        reusable_assets: assets,
        runtime_telemetry: telemetry,
        baseline_imprint_sim,
    })
}

trait EpisodeIdHelper {
    fn episode_id_string(&self) -> String;
}

impl EpisodeIdHelper for CorpusEpisodeSpec {
    fn episode_id_string(&self) -> String {
        self.id.clone()
    }
}

fn scan_llm_trace(path: &Path, tel: &mut RuntimeTelemetryDigest, synth_dur_sum_ms: &mut u64) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    for line in raw.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        tel.total_llm_calls += 1;
        let role = val.get("role").and_then(|v| v.as_str()).unwrap_or("");
        let dur_ms = val
            .get("duration_ms")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let rc = val
            .pointer("/response/reasoning_content")
            .and_then(|v| v.as_str())
            .map(str::len)
            .unwrap_or(0);
        let msg_cnt = val
            .pointer("/request/messages")
            .and_then(|v| v.as_array())
            .map(Vec::len)
            .unwrap_or(0);
        if role.to_ascii_lowercase().contains("synth") {
            tel.synthesizer_calls += 1;
            *synth_dur_sum_ms = synth_dur_sum_ms.saturating_add(dur_ms);
        } else {
            tel.worker_calls += 1;
            if msg_cnt <= 2 && rc > tel.worker_cold_rc_max {
                tel.worker_cold_rc_max = rc;
            }
        }
    }
}

fn scan_stderr_log(path: &Path, tel: &mut RuntimeTelemetryDigest) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    for raw_line in raw.lines() {
        let line = strip_ansi(raw_line);
        if line.contains("reasoning_phase_salvaged") {
            let tier = extract_kv_token(&line, "tier=").unwrap_or_else(|| "unknown".to_owned());
            let trig = extract_quoted_kv(&line, "trigger=").unwrap_or_else(|| "unknown".to_owned());
            *tel.salvages_by_tier.entry(tier).or_insert(0) += 1;
            *tel.salvages_by_trigger.entry(trig).or_insert(0) += 1;
            if let Some(score_s) = extract_kv_token(&line, "spin_score=")
                && let Ok(score) = score_s.parse::<f64>()
            {
                let pct = (score * 100.0).round().clamp(0.0, 100.0) as u32;
                if pct > tel.max_spin_score_pct {
                    tel.max_spin_score_pct = pct;
                }
                if score >= 0.50 {
                    tel.spin_scores_over_half += 1;
                }
            }
        }
        if line.contains("unregistered tool call") {
            tel.unregistered_tool_calls += 1;
        }
    }
}

fn extract_kv_token(line: &str, key: &str) -> Option<String> {
    let after = line.split(key).nth(1)?;
    let tok = after.split_whitespace().next()?;
    let trimmed = tok.trim_matches('"');
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn extract_quoted_kv(line: &str, key: &str) -> Option<String> {
    let needle = format!("{key}\"");
    let after = line.split(&needle).nth(1)?;
    let val = after.split('"').next()?;
    (!val.is_empty()).then(|| val.to_owned())
}

fn collect_reusable_assets(
    ep_id: &str,
    round_dir: &Path,
    redactor: &SecretRedactor,
    out: &mut Vec<ReusableAssetEntry>,
) {
    let chal_dir = round_dir.parent().unwrap_or(round_dir);
    let replay_dir = chal_dir.join("replay_bundle");
    for (fname, kind) in [
        ("replay_solve.py", "replay_script"),
        ("offline_playbook.md", "playbook"),
    ] {
        let p = replay_dir.join(fname);
        if p.is_file()
            && !out.iter().any(|a| a.relative_path == p.display().to_string())
            && let Ok(txt) = std::fs::read_to_string(&p)
        {
            out.push(ReusableAssetEntry {
                episode_id: ep_id.to_owned(),
                kind: kind.to_owned(),
                relative_path: p.display().to_string(),
                preview: redactor.redact_str(&compact_line(&txt, 160)),
            });
        }
    }
}

fn collect_corpus_top_level_assets(
    corpus_root: &Path,
    redactor: &SecretRedactor,
    out: &mut Vec<ReusableAssetEntry>,
) {
    let candidates = [
        corpus_root.join("solved_notes"),
        corpus_root
            .parent()
            .map(|p| p.join("solved_notes"))
            .unwrap_or_else(|| PathBuf::from("")),
    ];
    for dir in candidates {
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        files.sort();
        for fp in files.into_iter().take(20) {
            if let Ok(txt) = std::fs::read_to_string(&fp) {
                let stem = fp.file_stem().and_then(|s| s.to_str()).unwrap_or("note");
                out.push(ReusableAssetEntry {
                    episode_id: stem.to_owned(),
                    kind: "solved_note".to_owned(),
                    relative_path: fp.display().to_string(),
                    preview: redactor.redact_str(&compact_line(&txt, 180)),
                });
            }
        }
    }
}

/// Renders `(a)` zero-hit local search / KB gap markdown report.
pub fn render_kb_gaps_md(digest: &CorpusDigest) -> String {
    let mut md = String::from("# Zero-Hit Local Search & Knowledge Base Gaps\n\n");
    if digest.zero_hit_searches.is_empty() {
        md.push_str("No zero-hit local search queries detected in this corpus.\n");
        return md;
    }
    let _ = writeln!(md, "| Count | Episodes | Search Command Preview |");
    let _ = writeln!(md, "| :---: | :--- | :--- |");
    for gap in &digest.zero_hit_searches {
        let eps = gap.episodes.join(", ");
        let cmd = gap.command_preview.replace('|', "\\|");
        let _ = writeln!(md, "| {} | `{}` | `{}` |", gap.count, eps, cmd);
    }
    md
}

/// Renders `(b)` reusable scripts, playbooks & solved-notes index markdown.
pub fn render_reusable_assets_md(digest: &CorpusDigest) -> String {
    let mut md = String::from("# Consolidated Reusable Scripts & Solved Assets Index\n\n");
    if digest.reusable_assets.is_empty() {
        md.push_str("No replay scripts, playbooks, or solved notes found under corpus root.\n");
        return md;
    }
    let _ = writeln!(md, "| Episode | Kind | File | Preview |");
    let _ = writeln!(md, "| :--- | :---: | :--- | :--- |");
    for asset in &digest.reusable_assets {
        let prev = asset.preview.replace('|', "\\|");
        let fname = Path::new(&asset.relative_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&asset.relative_path);
        let _ = writeln!(
            md,
            "| `{}` | `{}` | `{}` | {} |",
            asset.episode_id, asset.kind, fname, prev
        );
    }
    md
}

/// Renders `(c)` data-backed runtime telemetry & TOML tuning recommendations markdown.
pub fn render_tuning_recommendations_md(digest: &CorpusDigest) -> String {
    let t = &digest.runtime_telemetry;
    let mut md = String::from("# Runtime Telemetry & Profile Tuning Recommendations\n\n");
    let _ = writeln!(md, "- Total LLM calls scanned: `{}` (workers: `{}`, synthesizer: `{}`)", t.total_llm_calls, t.worker_calls, t.synthesizer_calls);
    let _ = writeln!(md, "- Synthesizer avg latency: `{:.1}s`", t.synthesizer_avg_secs);
    let _ = writeln!(md, "- Worker cold-start max reasoning chars: `{}`", t.worker_cold_rc_max);
    let _ = writeln!(md, "- Salvages by tier: `{:?}`", t.salvages_by_tier);
    let _ = writeln!(md, "- Salvages by trigger: `{:?}`", t.salvages_by_trigger);
    let _ = writeln!(md, "- Spin scores >= 0.50: `{}` (max score: `{:.2}`)", t.spin_scores_over_half, t.max_spin_score_pct as f64 / 100.0);
    let _ = writeln!(md, "- Unregistered tool-name retries: `{}`\n", t.unregistered_tool_calls);

    md.push_str("## Actionable Tuning Observations\n\n");
    let mut any = false;
    let synth_salvages = t.salvages_by_tier.get("Synthesizer").copied().unwrap_or(0);
    if t.synthesizer_calls > 0 && (synth_salvages * 100 / t.synthesizer_calls) >= 25 {
        any = true;
        let _ = writeln!(
            md,
            "- **Synthesizer salvage rate elevated ({}/{})**: consider tightening `reasoning_guard.synthesizer.max_reasoning_chars` or lowering `thinking_budget_tokens.synthesizer`.",
            synth_salvages, t.synthesizer_calls
        );
    }
    if t.worker_cold_rc_max > 8_000 {
        any = true;
        let _ = writeln!(
            md,
            "- **Worker cold-start peak high (`{} chars`)**: tighten `frontier_pump_slice_chars` or cold-start soft-pacing watermark.",
            t.worker_cold_rc_max
        );
    }
    if t.spin_scores_over_half > 0 && t.max_spin_score_pct < 65 {
        any = true;
        let _ = writeln!(
            md,
            "- **Shadow spin calibration**: `{}` streams reached score `0.50..{:.2}` below `0.65` threshold; consider calibrating spin threshold or per-signal enforce policy.",
            t.spin_scores_over_half,
            t.max_spin_score_pct as f64 / 100.0
        );
    }
    if t.unregistered_tool_calls > 0 && t.worker_calls > 0 && (t.unregistered_tool_calls * 100 / t.worker_calls) >= 1 {
        any = true;
        let _ = writeln!(
            md,
            "- **Malformed tool-name rate >= 1% (`{}/{}`)**: verify `min_effort_floor = \"medium\"` and `malformed_tool_sticky_turns`.",
            t.unregistered_tool_calls, t.worker_calls
        );
    }
    if !any {
        md.push_str("- All observed runtime guardrails are within healthy thresholds; no TOML override changes required.\n");
    }
    md
}
