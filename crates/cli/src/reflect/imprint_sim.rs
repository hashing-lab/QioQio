//! Zero-token deterministic `M02` Push Imprint replay simulator (`reflect sim`).
//!
//! Replays archived `events.jsonl` episode logs through the exact live
//! `RecencyImprintCoordinator` and `StepActivityMonitor` state machines so candidate
//! trigger edits can be scored on target recall, cross-domain false positives, and
//! trigger latency in milliseconds before any LLM or live run touches them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use qioqio_core::{EventEnvelope, EventPayload};
use qioqio_plugins::m02_progressive_skills::{
    CompiledImprintRule, ImprintCoordinatorConfig, ImprintToolOutcome, RecencyImprintCoordinator,
    load_compiled_imprints_with_overlays,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    DEFAULT_ACTIVITY_WINDOW_SIZE, StepActivityMonitor, ToolStepObservation,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Optional operator-supplied corpus manifest annotating archived episodes with
/// expected and forbidden imprint IDs for precision/recall gating.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CorpusManifest {
    #[serde(default)]
    pub episodes: Vec<CorpusEpisodeSpec>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CorpusEpisodeSpec {
    pub id: String,
    pub events_path: PathBuf,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub is_resumed: bool,
    #[serde(default)]
    pub expected_imprints: Vec<String>,
    #[serde(default)]
    pub forbidden_imprints: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EpisodeFireEvent {
    pub imprint_id: String,
    pub step: usize,
    pub injected_chars: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EpisodeSimResult {
    pub episode_id: String,
    pub tags: Vec<String>,
    pub total_tool_steps: usize,
    pub fires_by_imprint: BTreeMap<String, usize>,
    pub first_fire_step: BTreeMap<String, usize>,
    pub injected_chars_total: usize,
    pub missed_expected: Vec<String>,
    pub triggered_forbidden: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImprintAggregateMetric {
    pub imprint_id: String,
    pub skill_name: String,
    pub total_fires: usize,
    pub episodes_fired: usize,
    pub total_episodes: usize,
    pub expected_episodes: usize,
    pub expected_hits: usize,
    pub forbidden_episodes: usize,
    pub forbidden_hits: usize,
    pub median_first_fire_step: Option<usize>,
    pub total_injected_chars: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImprintSimReport {
    pub episode_count: usize,
    pub rule_count: usize,
    pub total_expected_checks: usize,
    pub total_expected_hits: usize,
    pub total_forbidden_checks: usize,
    pub total_forbidden_hits: usize,
    pub per_imprint: Vec<ImprintAggregateMetric>,
    pub episodes: Vec<EpisodeSimResult>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimGateVerdict {
    Pass,
    RegressedForbiddenFp,
    RegressedExpectedRecall,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimComparison {
    pub verdict: SimGateVerdict,
    pub baseline_expected_hits: usize,
    pub candidate_expected_hits: usize,
    pub baseline_forbidden_hits: usize,
    pub candidate_forbidden_hits: usize,
    pub diagnostics: Vec<String>,
}

/// Discovers episodes from either a JSON `CorpusManifest` file or a directory tree
/// containing `events.jsonl` logs.
pub fn load_corpus_episodes(corpus_path: &Path) -> Result<Vec<CorpusEpisodeSpec>> {
    if corpus_path.is_file() {
        let is_jsonl = corpus_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
        if is_jsonl {
            let id = corpus_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("episode")
                .to_owned();
            return Ok(vec![CorpusEpisodeSpec {
                id,
                events_path: corpus_path.to_path_buf(),
                tags: Vec::new(),
                is_resumed: false,
                expected_imprints: Vec::new(),
                forbidden_imprints: Vec::new(),
            }]);
        }
        let raw = std::fs::read_to_string(corpus_path)
            .with_context(|| format!("failed to read corpus manifest {}", corpus_path.display()))?;
        let mut manifest: CorpusManifest = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse corpus manifest {}", corpus_path.display()))?;
        let base_dir = corpus_path.parent().unwrap_or_else(|| Path::new("."));
        for ep in &mut manifest.episodes {
            if ep.events_path.is_relative() {
                ep.events_path = base_dir.join(&ep.events_path);
            }
        }
        return Ok(manifest.episodes);
    }

    let mut found = Vec::new();
    collect_events_jsonl(corpus_path, &mut found);
    found.sort();
    let mut episodes = Vec::with_capacity(found.len());
    for path in found {
        let rel = path.strip_prefix(corpus_path).unwrap_or(&path);
        let id = derive_episode_id(rel);
        let is_resumed = id.contains("round-2")
            || id.contains("round-3")
            || id.contains("round-4")
            || id.contains("resume");
        episodes.push(CorpusEpisodeSpec {
            id,
            events_path: path,
            tags: Vec::new(),
            is_resumed,
            expected_imprints: Vec::new(),
            forbidden_imprints: Vec::new(),
        });
    }
    Ok(episodes)
}

fn collect_events_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == ".git" || n == "node_modules" || n == ".archive")
            {
                continue;
            }
            collect_events_jsonl(&path, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some("events.jsonl") {
            out.push(path);
        }
    }
}

fn derive_episode_id(rel: &Path) -> String {
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
        .filter(|s| s != "session" && s != "events.jsonl" && s != ".")
        .collect();
    if parts.is_empty() {
        "episode".to_owned()
    } else {
        parts.join("/")
    }
}

fn parse_events_jsonl(path: &Path) -> Result<Vec<EventEnvelope>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let mut events = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(env) = serde_json::from_str::<EventEnvelope>(trimmed) {
            events.push(env);
        }
    }
    Ok(events)
}

fn extract_imprint_ids_from_rendered(blocks: &[String]) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for blk in blocks {
        // Rendered format: `<skill_imprint id="..." skill="..." ...>`
        if let Some(after) = blk.split("id=\"").nth(1)
            && let Some(id) = after.split('"').next()
            && !id.is_empty()
        {
            out.push((id.to_owned(), blk.len()));
        }
    }
    out
}

/// Replays one episode's `events.jsonl` against `compiled_rules` with zero LLM calls.
pub fn simulate_episode(
    ep: &CorpusEpisodeSpec,
    compiled_rules: &[CompiledImprintRule],
) -> Result<EpisodeSimResult> {
    let events = parse_events_jsonl(&ep.events_path)?;
    let mut coord = RecencyImprintCoordinator::new(
        compiled_rules.to_vec(),
        ImprintCoordinatorConfig::default(),
    );
    let mut monitor = StepActivityMonitor::new(DEFAULT_ACTIVITY_WINDOW_SIZE);

    if ep.is_resumed {
        coord.on_session_resume();
    }
    coord.on_worker_cold_start();

    let mut fires_by_imprint: BTreeMap<String, usize> = BTreeMap::new();
    let mut first_fire_step: BTreeMap<String, usize> = BTreeMap::new();
    let mut injected_chars_total: usize = 0;

    let mut record_render = |coord: &mut RecencyImprintCoordinator, step: usize| {
        let blocks = coord.render_for_turn(false, None);
        for (id, chars) in extract_imprint_ids_from_rendered(&blocks) {
            *fires_by_imprint.entry(id.clone()).or_insert(0) += 1;
            first_fire_step.entry(id).or_insert(step);
            injected_chars_total = injected_chars_total.saturating_add(chars);
        }
    };

    // Initial cold-start / session-resume turn render.
    let mut pending_calls: BTreeMap<String, (String, Value)> = BTreeMap::new();
    let mut pending_ledger_delta = false;
    let mut step = 0usize;
    let mut cold_rendered = false;

    for ev in &events {
        match &ev.payload {
            EventPayload::UserInput { content, .. } => {
                coord.observe_context(content);
                if !cold_rendered {
                    record_render(&mut coord, 0);
                    cold_rendered = true;
                }
            }
            EventPayload::ToolCall {
                call_id,
                tool_name,
                arguments,
            } => {
                if !cold_rendered {
                    record_render(&mut coord, 0);
                    cold_rendered = true;
                }
                pending_calls.insert(
                    call_id.as_str().to_owned(),
                    (tool_name.clone(), arguments.clone()),
                );
            }
            EventPayload::BlackboardMutation { .. } | EventPayload::VerificationResult { .. } => {
                pending_ledger_delta = true;
            }
            EventPayload::ToolResult {
                call_id, output, ..
            } => {
                step = step.saturating_add(1);
                let (tool_name, arguments) = pending_calls
                    .remove(call_id.as_str())
                    .unwrap_or_else(|| ("unknown".to_owned(), Value::Null));
                let exit_code = output
                    .metadata
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .map(|c| c as i32);
                let obs = ToolStepObservation::from_call_and_output(
                    step,
                    &tool_name,
                    &arguments,
                    exit_code,
                    output.is_error,
                    &output.content,
                    pending_ledger_delta,
                );
                monitor.record_tool_observation(obs);
                let snap = monitor.snapshot();

                let meta_map: BTreeMap<String, Value> = output
                    .metadata
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                coord.on_tool_executed(ImprintToolOutcome {
                    tool_name: &tool_name,
                    arguments: &arguments,
                    output_content: &output.content,
                    output_metadata: &meta_map,
                    offloaded_path: output.offloaded_path.as_deref(),
                    is_error: output.is_error,
                    ledger_delta: pending_ledger_delta,
                });
                if snap.homogeneous_non_delta_streak > 0 {
                    coord.on_zero_variance_streak(snap.homogeneous_non_delta_streak);
                }
                if snap.loop_stall_steps > 0 {
                    coord.on_stall_warning(snap.loop_stall_steps);
                }
                pending_ledger_delta = false;
                record_render(&mut coord, step);
            }
            _ => {}
        }
    }
    if !cold_rendered {
        record_render(&mut coord, 0);
    }

    let missed_expected: Vec<String> = ep
        .expected_imprints
        .iter()
        .filter(|id| !fires_by_imprint.contains_key(id.as_str()))
        .cloned()
        .collect();
    let triggered_forbidden: Vec<String> = ep
        .forbidden_imprints
        .iter()
        .filter(|id| fires_by_imprint.contains_key(id.as_str()))
        .cloned()
        .collect();

    Ok(EpisodeSimResult {
        episode_id: ep.id.clone(),
        tags: ep.tags.clone(),
        total_tool_steps: step,
        fires_by_imprint,
        first_fire_step,
        injected_chars_total,
        missed_expected,
        triggered_forbidden,
    })
}

/// Runs deterministic `M02` imprint replay over an entire corpus using the exact
/// live skill + isolated overlay discovery rules.
pub fn simulate_corpus(
    episodes: &[CorpusEpisodeSpec],
    skill_roots: &[PathBuf],
    overlay_roots: &[PathBuf],
    skill_filter: &[String],
) -> Result<ImprintSimReport> {
    let rules = load_compiled_imprints_with_overlays(skill_roots, overlay_roots, skill_filter);
    let mut ep_results = Vec::with_capacity(episodes.len());
    for ep in episodes {
        ep_results.push(simulate_episode(ep, &rules)?);
    }

    let mut per_imprint = Vec::with_capacity(rules.len());
    let mut total_expected_checks = 0usize;
    let mut total_expected_hits = 0usize;
    let mut total_forbidden_checks = 0usize;
    let mut total_forbidden_hits = 0usize;

    let mut seen_rule_ids = BTreeSet::new();
    for rule in &rules {
        let id = &rule.spec.id;
        if !seen_rule_ids.insert(id.clone()) {
            continue;
        }
        let mut total_fires = 0usize;
        let mut episodes_fired = 0usize;
        let mut expected_episodes = 0usize;
        let mut expected_hits = 0usize;
        let mut forbidden_episodes = 0usize;
        let mut forbidden_hits = 0usize;
        let mut first_steps = Vec::new();

        for (ep, res) in episodes.iter().zip(ep_results.iter()) {
            let cnt = res.fires_by_imprint.get(id).copied().unwrap_or(0);
            if cnt > 0 {
                total_fires = total_fires.saturating_add(cnt);
                episodes_fired = episodes_fired.saturating_add(1);
                if let Some(&fs) = res.first_fire_step.get(id) {
                    first_steps.push(fs);
                }
            }
            if ep.expected_imprints.iter().any(|x| x == id) {
                expected_episodes += 1;
                if cnt > 0 {
                    expected_hits += 1;
                }
            }
            if ep.forbidden_imprints.iter().any(|x| x == id) {
                forbidden_episodes += 1;
                if cnt > 0 {
                    forbidden_hits += 1;
                }
            }
        }
        first_steps.sort_unstable();
        let median_first_fire_step = if first_steps.is_empty() {
            None
        } else {
            Some(first_steps[first_steps.len() / 2])
        };
        let approx_chars = total_fires.saturating_mul(rule.spec.body.len() + 64);
        per_imprint.push(ImprintAggregateMetric {
            imprint_id: id.clone(),
            skill_name: rule.skill_name.clone(),
            total_fires,
            episodes_fired,
            total_episodes: episodes.len(),
            expected_episodes,
            expected_hits,
            forbidden_episodes,
            forbidden_hits,
            median_first_fire_step,
            total_injected_chars: approx_chars,
        });
        total_expected_checks += expected_episodes;
        total_expected_hits += expected_hits;
        total_forbidden_checks += forbidden_episodes;
        total_forbidden_hits += forbidden_hits;
    }

    Ok(ImprintSimReport {
        episode_count: episodes.len(),
        rule_count: rules.len(),
        total_expected_checks,
        total_expected_hits,
        total_forbidden_checks,
        total_forbidden_hits,
        per_imprint,
        episodes: ep_results,
    })
}

/// Compares baseline vs candidate simulation reports using lexicographic safety rules:
/// 1. Forbidden cross-domain FP MUST NOT increase.
/// 2. Expected target recall MUST NOT decrease.
pub fn compare_sim_reports(
    baseline: &ImprintSimReport,
    candidate: &ImprintSimReport,
) -> SimComparison {
    let mut diagnostics = Vec::new();
    let verdict = if candidate.total_forbidden_hits > baseline.total_forbidden_hits {
        diagnostics.push(format!(
            "forbidden cross-domain FP increased: {} -> {}",
            baseline.total_forbidden_hits, candidate.total_forbidden_hits
        ));
        SimGateVerdict::RegressedForbiddenFp
    } else if candidate.total_expected_hits < baseline.total_expected_hits {
        diagnostics.push(format!(
            "expected recall regressed: {}/{} -> {}/{}",
            baseline.total_expected_hits,
            baseline.total_expected_checks,
            candidate.total_expected_hits,
            candidate.total_expected_checks
        ));
        SimGateVerdict::RegressedExpectedRecall
    } else {
        diagnostics.push(format!(
            "gate passed: expected_hits {}/{} -> {}/{}, forbidden_fp {} -> {}",
            baseline.total_expected_hits,
            baseline.total_expected_checks,
            candidate.total_expected_hits,
            candidate.total_expected_checks,
            baseline.total_forbidden_hits,
            candidate.total_forbidden_hits
        ));
        SimGateVerdict::Pass
    };
    SimComparison {
        verdict,
        baseline_expected_hits: baseline.total_expected_hits,
        candidate_expected_hits: candidate.total_expected_hits,
        baseline_forbidden_hits: baseline.total_forbidden_hits,
        candidate_forbidden_hits: candidate.total_forbidden_hits,
        diagnostics,
    }
}
