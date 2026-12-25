//! Layer-1 deterministic `0ms` passive observer for `m17_radix_control`.
//!
//! 100% domain-agnostic core: tracks action fingerprints, consumes `$QIOQIO_FRONTIER_SINK`
//! JSONL incrementally via byte cursor, captures bounded raw evidence slices (`<= 12` entries),
//! and invokes `cyber_extractor` strictly when `ExtractorMode::Cyber` is configured.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{SystemTime, UNIX_EPOCH};

use qioqio_core::{ToolCallSpec, ToolContext, ToolOutput, canonical_json_string, fnv1a_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::cyber_extractor;
use super::state::{
    IdentityScope, OutcomeClass, RadixSharedState, ScopedObservation, is_ephemeral_identity,
};

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub fn normalize_identity_id(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

pub fn canonicalize_surface(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme_l = scheme.to_ascii_lowercase();
        let rest_clean = if scheme_l == "http" || scheme_l == "https" {
            rest.split(['?', '#']).next().unwrap_or(rest)
        } else {
            rest
        };
        let (auth, path) = rest_clean
            .find('/')
            .map_or((rest_clean, ""), |i| (&rest_clean[..i], &rest_clean[i..]));
        let norm_path = if path.len() > 1 { path.trim_end_matches('/') } else { path };
        format!("{scheme_l}://{}{norm_path}", auth.to_ascii_lowercase())
    } else if trimmed.starts_with('/') && trimmed.len() > 1 {
        trimmed.trim_end_matches('/').to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn canonicalize_surface_with_aliases(raw: &str, primary_hosts: &[String]) -> String {
    let norm = canonicalize_surface(raw);
    if norm.is_empty() || primary_hosts.is_empty() {
        return norm;
    }
    let Some((scheme, rest)) = norm.split_once("://") else {
        return norm;
    };
    let (auth, path) = rest
        .find('/')
        .map_or((rest, ""), |i| (&rest[..i], &rest[i..]));
    let (userinfo_prefix, host_port) = auth
        .rsplit_once('@')
        .map_or(("", auth), |(u, hp)| (u, hp));
    let (host, port_suffix) = split_authority_host_port(host_port);
    if host.is_empty() {
        return norm;
    }
    let host_l = host.trim_matches(['[', ']']).to_ascii_lowercase();
    let Some(idx) = primary_hosts.iter().position(|h| h == &host_l) else {
        return norm;
    };
    let alias = if idx == 0 {
        "primary".to_owned()
    } else {
        format!("primary-{idx}")
    };
    if userinfo_prefix.is_empty() {
        format!("{scheme}://{alias}{port_suffix}{path}")
    } else {
        format!("{scheme}://{userinfo_prefix}@{alias}{port_suffix}{path}")
    }
}

fn split_authority_host_port(host_port: &str) -> (&str, &str) {
    if let Some(after_open) = host_port.strip_prefix('[') {
        if let Some(close) = after_open.find(']') {
            let host = &host_port[..close + 2];
            let rest = &host_port[close + 2..];
            return (host, rest);
        }
        return (host_port, "");
    }
    if let Some(colon) = host_port.rfind(':') {
        let port_part = &host_port[colon + 1..];
        if !port_part.is_empty() && port_part.bytes().all(|b| b.is_ascii_digit()) {
            return (&host_port[..colon], &host_port[colon..]);
        }
    }
    (host_port, "")
}

pub fn clip_chars(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let prefix: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{prefix}...")
    } else {
        head
    }
}

const MAX_SNIPPET_BYTES: usize = 16 * 1024;
const MAX_SINK_READ_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractorMode {
    #[default]
    Generic,
    Cyber,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSurfaceSignal {
    pub surface: String,
    pub condition: String,
    pub priority: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewIdentitySignal {
    pub id: String,
    pub label: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedOutcome {
    pub surface: String,
    pub identity: String,
    pub condition: String,
    pub outcome_code: Option<u16>,
    pub outcome_class: OutcomeClass,
}

#[derive(Clone, Debug, Default)]
pub struct ExtractedSignals {
    pub surfaces: Vec<NewSurfaceSignal>,
    pub identities: Vec<NewIdentitySignal>,
    pub observations: Vec<ObservedOutcome>,
    pub verified_assets: Vec<String>,
    pub recall_cues: Vec<String>,
    pub reported_verified_goals: Option<usize>,
    pub goal_rejected_count: u32,
    pub all_solved: bool,
}

pub fn bounded_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub fn resolve_sink_path(tool_ctx: &ToolContext, config_sink: Option<&PathBuf>) -> Option<PathBuf> {
    if let Some(val) = tool_ctx
        .env
        .get("QIOQIO_FRONTIER_SINK")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(val));
    }
    if let Some(p) = config_sink.filter(|p| !p.as_os_str().is_empty()) {
        return Some(p.clone());
    }
    std::env::var_os("QIOQIO_FRONTIER_SINK")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

#[allow(clippy::too_many_arguments)]
pub fn observe_tool_call(
    shared: &Arc<RadixSharedState>,
    sink_cursors: &Arc<StdMutex<HashMap<PathBuf, u64>>>,
    extractor_mode: ExtractorMode,
    config_sink_path: Option<&PathBuf>,
    is_subagent: bool,
    tool_ctx: &ToolContext,
    call: &ToolCallSpec,
    output: &ToolOutput,
) {
    let now_ms = shared.now_ms();
    let args_hash = fnv1a_hex(canonical_json_string(&call.arguments).as_bytes());
    let snippet = bounded_utf8_prefix(&output.content, MAX_SNIPPET_BYTES);
    if !is_subagent {
        let _ = shared.update_action_fingerprint(&call.name, &args_hash);
        let _ = shared.record_tool_error_fingerprint(&call.name, output.is_error, snippet);
    }

    let mut signals = ExtractedSignals::default();
    extract_generic_tool_signals(call, output, &mut signals);

    let is_research_tool = call.name.starts_with("fact_")
        || matches!(call.name.as_str(), "web_search" | "web_fetch");
    if extractor_mode == ExtractorMode::Cyber && !is_research_tool {
        let (known_identities, step) = shared.read_state(|s| (s.identities.clone(), s.telemetry.total_steps + 1));
        let cyber = cyber_extractor::extract_cyber_signals(
            &call.name, &call.arguments, snippet, output.is_error, &known_identities, step,
        );
        merge_signals(&mut signals, cyber);
    }

    if let Some(sink_path) = resolve_sink_path(tool_ctx, config_sink_path) {
        ingest_sink_incremental(&sink_path, sink_cursors, extractor_mode, &mut signals);
    }

    if is_research_tool {
        signals.recall_cues.clear();
    } else if !signals.recall_cues.is_empty() {
        shared.record_recall_cues(&signals.recall_cues);
    }

    let has_non_transient_obs = signals.observations.iter().any(|o| {
        !matches!(
            o.outcome_class,
            OutcomeClass::TransientError | OutcomeClass::Unknown
        )
    });
    let has_transient_obs = signals
        .observations
        .iter()
        .any(|o| o.outcome_class == OutcomeClass::TransientError);

    let step_num = shared.write_state(|state| {
        state.telemetry.total_steps = state.telemetry.total_steps.saturating_add(1);
        let current_step = state.telemetry.total_steps;
        let prev_epoch = state.telemetry.progress_epoch;
        let evidence_ref = format!("step:{current_step}:{}", call.call_id);

        for ident in &signals.identities {
            let ephemeral = is_ephemeral_identity(&ident.id, &ident.kind);
            state.register_identity(
                IdentityScope {
                    id: ident.id.clone(), label: ident.label.clone(),
                    kind: ident.kind.clone(), discovered_at_step: current_step,
                    ephemeral,
                    stale: false,
                },
                now_ms,
            );
        }
        for surf in &signals.surfaces {
            state.upsert_frontier(&surf.surface, &surf.condition, surf.priority, now_ms);
        }
        for obs in &signals.observations {
            state.record_observation(
                ScopedObservation {
                    surface: obs.surface.clone(), identity: obs.identity.clone(),
                    condition: obs.condition.clone(), outcome_code: obs.outcome_code,
                    outcome_class: obs.outcome_class, raw_evidence_ref: evidence_ref.clone(),
                    observed_at_step: current_step, timestamp_ms: now_ms,
                },
                now_ms,
            );
        }
        for asset in &signals.verified_assets {
            state.record_verified_asset(asset, now_ms);
        }
        let goals_advanced =
            state.update_verified_goals(signals.reported_verified_goals, signals.all_solved, now_ms);
        if goals_advanced {
            shared
                .last_alerted_goal_rejection_streak
                .store(0, std::sync::atomic::Ordering::Release);
        } else if !is_subagent && signals.goal_rejected_count > 0 {
            state.record_goal_rejection(signals.goal_rejected_count);
        }

        if !is_subagent {
            if has_non_transient_obs {
                state.telemetry.consecutive_transient_errors = 0;
                shared
                    .last_alerted_transient_streak
                    .store(0, std::sync::atomic::Ordering::Release);
            } else if has_transient_obs {
                state.telemetry.consecutive_transient_errors =
                    state.telemetry.consecutive_transient_errors.saturating_add(1);
            }
        }

        if state.telemetry.progress_epoch == prev_epoch {
            if !is_subagent {
                state.telemetry.stagnation_steps = state.telemetry.stagnation_steps.saturating_add(1);
            }
        } else {
            shared.last_nudged_stagnation_step.store(0, std::sync::atomic::Ordering::Release);
        }
        state.telemetry.stagnation_secs = now_ms.saturating_sub(state.telemetry.last_progress_ms) / 1000;
        current_step
    });

    shared.unmapped_steps.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let args_preview = clip_chars(&canonical_json_string(&call.arguments), 240);
    let out_preview = clip_chars(snippet, 640);
    shared.push_raw_slice(format!(
        "[step {step_num} tool={} err={}] args={} => {}",
        call.name, output.is_error, args_preview, out_preview
    ));
    shared.persist();
}

fn extract_generic_tool_signals(call: &ToolCallSpec, output: &ToolOutput, signals: &mut ExtractedSignals) {
    if output.is_error {
        return;
    }
    if matches!(
        call.name.as_str(),
        "write" | "edit" | "apply_patch" | "hashline_edit"
    )
        && let Some(path) = str_field(&call.arguments, &["path", "file_path"])
    {
        // Exclude agent-authored markdown prose notes from `verified_assets` so
        // unstructured handoff/summary prose cannot bypass clean-session isolation.
        let lower = path.to_ascii_lowercase();
        if !lower.ends_with(".md") && !lower.ends_with(".markdown") {
            signals.verified_assets.push(format!("artifact:{path}"));
        }
    }
}

fn merge_signals(dst: &mut ExtractedSignals, src: ExtractedSignals) {
    dst.surfaces.extend(src.surfaces);
    dst.identities.extend(src.identities);
    dst.observations.extend(src.observations);
    dst.verified_assets.extend(src.verified_assets);
    dst.recall_cues.extend(src.recall_cues);
    if let Some(g) = src.reported_verified_goals {
        dst.reported_verified_goals = Some(dst.reported_verified_goals.map_or(g, |c| c.max(g)));
    }
    dst.goal_rejected_count = dst.goal_rejected_count.saturating_add(src.goal_rejected_count);
    dst.all_solved |= src.all_solved;
}

pub fn ingest_sink_incremental(
    path: &Path,
    cursors: &Arc<StdMutex<HashMap<PathBuf, u64>>>,
    extractor_mode: ExtractorMode,
    signals: &mut ExtractedSignals,
) {
    let mut guard = cursors.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Ok(mut file) = File::open(path) else { return };
    let Ok(meta) = file.metadata() else { return };
    let file_len = meta.len();
    let mut cursor = guard.get(path).copied().unwrap_or(0);
    if file_len < cursor { cursor = 0; }
    if file_len == cursor || file.seek(SeekFrom::Start(cursor)).is_err() { return; }

    let to_read = usize::try_from((file_len - cursor).min(MAX_SINK_READ_BYTES as u64)).unwrap_or(MAX_SINK_READ_BYTES);
    let mut buf = vec![0u8; to_read];
    let Ok(n) = file.read(&mut buf) else { return };
    if n == 0 { return; }
    buf.truncate(n);

    let (mut consumed, mut offset) = (0usize, 0usize);
    for raw_seg in buf.split_inclusive(|&b| b == b'\n') {
        let seg_len = raw_seg.len();
        let has_nl = raw_seg.ends_with(b"\n");
        let text = String::from_utf8_lossy(raw_seg);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            if has_nl { consumed = offset + seg_len; }
            offset += seg_len;
            continue;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(val) => {
                parse_sink_value(&val, extractor_mode, signals);
                consumed = offset + seg_len;
            }
            Err(_) if has_nl => consumed = offset + seg_len,
            Err(_) => break,
        }
        offset += seg_len;
    }

    if consumed > 0 {
        guard.insert(path.to_path_buf(), cursor.saturating_add(consumed as u64));
    }
}

fn str_field<'a>(val: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| val.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn map_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn push_surface_or_obs(obj: &Map<String, Value>, surface: &str, cond: String, prio: u8, signals: &mut ExtractedSignals) {
    if let Some(code) = obj.get("outcome_code").and_then(Value::as_u64).and_then(|c| u16::try_from(c).ok()) {
        let identity = obj.get("identity").and_then(Value::as_str).unwrap_or("anonymous").to_owned();
        signals.observations.push(ObservedOutcome {
            surface: surface.to_owned(), identity, condition: cond,
            outcome_code: Some(code), outcome_class: OutcomeClass::from_status_code(code),
        });
    } else {
        signals.surfaces.push(NewSurfaceSignal { surface: surface.to_owned(), condition: cond, priority: prio });
    }
}

fn parse_sink_value(val: &Value, extractor_mode: ExtractorMode, signals: &mut ExtractedSignals) {
    let Some(obj) = val.as_object() else { return };
    let kind = obj.get("record_kind").and_then(Value::as_str).unwrap_or("surface").trim().to_ascii_lowercase();
    match kind.as_str() {
        "goal" => {
            let goal_count = obj
                .get("verified_goals")
                .or_else(|| {
                    (extractor_mode == ExtractorMode::Cyber)
                        .then(|| obj.get("correct_flag_count"))
                        .flatten()
                })
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            if let Some(count) = goal_count {
                signals.reported_verified_goals = Some(signals.reported_verified_goals.map_or(count, |c| c.max(count)));
            }
            if obj.get("all_solved").and_then(Value::as_bool) == Some(true) {
                signals.all_solved = true;
            }
            if obj.get("rejected").and_then(Value::as_bool) == Some(true) {
                signals.goal_rejected_count = signals.goal_rejected_count.saturating_add(1);
            }
        }
        "artifact" => {
            if let Some(p) = map_str(obj, &["source_path", "path"]) {
                signals.verified_assets.push(format!("artifact:{p}"));
            }
        }
        "lease" | "handle" => {
            let lk = map_str(obj, &["lease_kind", "kind"]).unwrap_or("").to_ascii_lowercase();
            let id = map_str(obj, &["id"]).unwrap_or("");
            let handle = map_str(obj, &["handle"]).unwrap_or("");
            if !id.is_empty() && (lk.contains("cred") || lk.contains("session") || lk.contains("token")) {
                signals.identities.push(NewIdentitySignal {
                    id: format!("lease:{id}"),
                    label: if handle.is_empty() { id.to_owned() } else { clip_chars(handle, 64) },
                    kind: lk,
                });
            }
            if let Some(addr) = map_str(obj, &["local_listen_addr", "target"]) {
                signals.surfaces.push(NewSurfaceSignal {
                    surface: addr.to_owned(), condition: "transport:lease".to_owned(), priority: 85,
                });
            }
        }
        "service_identity" | "observed_endpoint" => {
            if let Some(ep) = map_str(obj, &["endpoint", "host", "addr"]) {
                signals.surfaces.push(NewSurfaceSignal {
                    surface: ep.to_owned(), condition: "service:endpoint".to_owned(), priority: 80,
                });
            }
            if let Some(cue) = map_str(obj, &["cue", "component", "product"]) {
                signals.recall_cues.push(cue.to_owned());
            }
        }
        "cue" | "component" => {
            if let Some(cue) = map_str(obj, &["cue", "component", "product", "name"]) {
                signals.recall_cues.push(cue.to_owned());
            }
        }
        "evidence" => {
            if let Some(surface) = map_str(obj, &["target", "target_surface", "surface"]) {
                let cond = obj.get("condition").and_then(Value::as_str).unwrap_or("evidence").to_owned();
                push_surface_or_obs(obj, surface, cond, 80, signals);
            }
            if let Some(key) = map_str(obj, &["key"]) {
                signals.verified_assets.push(format!("evidence:{key}"));
            }
        }
        _ => {
            if let Some(uri) = map_str(obj, &["uri", "surface", "surface_key", "target"]) {
                let prio = if obj.get("trust").and_then(Value::as_str) == Some("confirmed") { 85 } else { 75 };
                let cond = obj.get("condition").and_then(Value::as_str).map(str::to_owned)
                    .or_else(|| obj.get("dims").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "default".to_owned());
                push_surface_or_obs(obj, uri, cond, prio, signals);
            }
        }
    }
}
