//! Layer-1 deterministic `0ms` passive observer for `m17_radix_control`.
//!
//! 100% domain-agnostic core: tracks action fingerprints, consumes `$QIOQIO_FRONTIER_SINK`
//! JSONL incrementally via byte cursor, captures bounded raw evidence slices (`<= 12` entries),
//! and invokes pluggable [`ObservationExtractor`] adapters synchronously within the state commit.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{SystemTime, UNIX_EPOCH};

use qioqio_core::{ToolCallSpec, ToolContext, ToolOutput, canonical_json_string, fnv1a_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::state::{
    FrontierStatus, IdentityScope, OutcomeClass, RadixSharedState, ReopenTrigger,
    ScopedObservation, is_code_surface_ref, is_ephemeral_identity, normalize_vantage,
    validate_code_surface_in_workdir,
};
use super::trace::trace_event_from_state;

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
        if scheme_l == "code" {
            let clean = rest.trim_start_matches("./");
            let norm = if clean.len() > 1 {
                clean.trim_end_matches('/')
            } else {
                clean
            };
            return format!("code://{norm}");
        }
        let rest_clean = if scheme_l == "http" || scheme_l == "https" {
            rest.split(['?', '#']).next().unwrap_or(rest)
        } else {
            rest
        };
        let (auth, path) = rest_clean
            .find('/')
            .map_or((rest_clean, ""), |i| (&rest_clean[..i], &rest_clean[i..]));
        let norm_path = if matches!(scheme_l.as_str(), "http" | "https") && path.is_empty() {
            "/"
        } else if path.len() > 1 {
            path.trim_end_matches('/')
        } else {
            path
        };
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
    pub vantage: String,
    pub priority: u8,
    pub status: FrontierStatus,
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
    pub vantage: String,
    pub outcome_code: Option<u16>,
    pub outcome_class: OutcomeClass,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReopenSignal {
    pub trigger: ReopenTrigger,
    pub target_surface: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ExtractedSignals {
    pub surfaces: Vec<NewSurfaceSignal>,
    pub identities: Vec<NewIdentitySignal>,
    pub observations: Vec<ObservedOutcome>,
    pub reopens: Vec<ReopenSignal>,
    pub local_tunnels: BTreeMap<String, Option<String>>,
    pub verified_assets: Vec<String>,
    pub recall_cues: Vec<String>,
    pub reported_verified_goals: Option<usize>,
    pub reported_target_goals: Option<usize>,
    pub goal_rejected_count: u32,
    pub all_solved: bool,
}

/// Read-only snapshot passed to pluggable Layer-1 [`ObservationExtractor`] adapters.
pub struct ExtractionContext<'a> {
    pub tool_name: &'a str,
    pub args: &'a Value,
    pub output: &'a str,
    pub is_error: bool,
    pub known_identities: &'a [IdentityScope],
    pub known_tunnels: &'a BTreeMap<String, Option<String>>,
    pub step: usize,
}

/// Narrow, domain-pluggable Layer-1 `0ms` observation extractor owned by `RadixControlPlugin`.
///
/// Runs synchronously inside `observe_tool_call` before the single-transaction `RadixState`
/// commit, so it propagates uniformly across Native `wrap_tool_call`, ACP `observe_external_tool`,
/// and `clone_for_subagent()` without hook-order races or double persistence.
pub trait ObservationExtractor: Send + Sync {
    fn name(&self) -> &'static str;
    fn extract(&self, ctx: &ExtractionContext<'_>) -> ExtractedSignals;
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
    extractors: &[Arc<dyn ObservationExtractor>],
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
        let (is_passive_read, is_active_validation) = classify_step_activity(shared, call, output);
        shared.record_step_activity(is_passive_read, is_active_validation);
    }

    let mut signals = ExtractedSignals::default();
    extract_generic_tool_signals(call, output, &mut signals);
    extract_passive_code_coverage_signals(shared, tool_ctx, call, output, &mut signals);

    let is_research_tool = call.name.starts_with("fact_")
        || matches!(call.name.as_str(), "web_search" | "web_fetch");
    if !extractors.is_empty() && !is_research_tool {
        let (known_identities, known_tunnels, step) = shared.read_state(|s| {
            (
                s.identities.clone(),
                s.local_tunnels.clone(),
                s.telemetry.total_steps + 1,
            )
        });
        let ext_ctx = ExtractionContext {
            tool_name: &call.name,
            args: &call.arguments,
            output: snippet,
            is_error: output.is_error,
            known_identities: &known_identities,
            known_tunnels: &known_tunnels,
            step,
        };
        for extractor in extractors {
            merge_signals(&mut signals, extractor.extract(&ext_ctx));
        }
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

    let (step_num, trace_events) = shared.write_state(|state| {
        state.telemetry.total_steps = state.telemetry.total_steps.saturating_add(1);
        let current_step = state.telemetry.total_steps;
        let prev_epoch = state.telemetry.progress_epoch;
        let evidence_ref = format!("step:{current_step}:{}", call.call_id);
        let mut traces = Vec::new();

        for (local_hp, remote_hp) in &signals.local_tunnels {
            state.register_local_tunnel(local_hp, remote_hp.as_deref());
        }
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
            if surf.status == FrontierStatus::Unexplored
                && !surf.surface.trim().ends_with('*')
                && is_code_surface_ref(&surf.surface)
                && tool_ctx.work_dir.is_dir()
                && !validate_code_surface_in_workdir(&surf.surface, &tool_ctx.work_dir)
            {
                continue;
            }
            let (created, updated) = state.upsert_frontier_entry_status(
                &surf.surface,
                &surf.condition,
                &surf.vantage,
                surf.priority,
                surf.status,
                now_ms,
            );
            if created || updated {
                traces.push(trace_event_from_state(
                    "frontier_upsert",
                    state,
                    surf.vantage.clone(),
                    serde_json::json!({
                        "surface": surf.surface,
                        "condition": surf.condition,
                        "priority": surf.priority,
                        "created": created,
                    }),
                ));
            }
        }
        for obs in &signals.observations {
            state.record_observation_with_vantage(
                ScopedObservation {
                    surface: obs.surface.clone(), identity: obs.identity.clone(),
                    condition: obs.condition.clone(), outcome_code: obs.outcome_code,
                    outcome_class: obs.outcome_class, raw_evidence_ref: evidence_ref.clone(),
                    observed_at_step: current_step, timestamp_ms: now_ms,
                },
                &obs.vantage,
                now_ms,
            );
        }
        for reopen in &signals.reopens {
            if matches!(
                reopen.trigger,
                ReopenTrigger::NewVantage { .. } | ReopenTrigger::EnvEpochBump { .. }
            ) {
                shared.reset_fact_recall_quota();
            }
            let count = state.apply_reopen_trigger(
                reopen.trigger.clone(),
                reopen.target_surface.as_deref(),
                now_ms,
            );
            traces.push(trace_event_from_state(
                "reopen",
                state,
                "",
                serde_json::json!({
                    "trigger": reopen.trigger,
                    "target_surface": reopen.target_surface,
                    "reopened_count": count,
                }),
            ));
        }
        for asset in &signals.verified_assets {
            state.record_verified_asset(asset, now_ms);
        }
        if let Some(target_n) = signals.reported_target_goals
            && state.telemetry.target_goals > 0
            && target_n > state.telemetry.target_goals
        {
            state.telemetry.target_goals = target_n;
        }
        let goals_advanced =
            state.update_verified_goals(signals.reported_verified_goals, signals.all_solved, now_ms);
        if goals_advanced {
            shared
                .last_alerted_goal_rejection_streak
                .store(0, std::sync::atomic::Ordering::Release);
            shared.mark_active_validation();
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
            shared.reset_nudge_backoff();
        }
        state.ensure_milestone_clock(now_ms);
        state.telemetry.stagnation_secs = now_ms.saturating_sub(state.telemetry.last_progress_ms) / 1000;
        state.telemetry.milestone_stagnation_secs =
            now_ms.saturating_sub(state.telemetry.last_milestone_ms) / 1000;
        (current_step, traces)
    });

    for ev in &trace_events {
        shared.emit_trace(ev);
    }

    shared.unmapped_steps.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let args_preview = clip_chars(&canonical_json_string(&call.arguments), 360);
    let out_preview = clip_chars(snippet, 560);
    shared.push_raw_slice(format!(
        "[step {step_num} tool={} err={}] args={} => {}",
        call.name, output.is_error, args_preview, out_preview
    ));
    shared.persist();
}

fn is_pure_read_only_shell_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || trimmed.contains('>') || trimmed.contains("<<") {
        return false;
    }
    let mut saw_segment = false;
    for raw_seg in trimmed.split([';', '|', '\n']) {
        for sub in raw_seg.split("&&") {
            let seg = sub.trim();
            if seg.is_empty() {
                continue;
            }
            let mut words = seg.split_whitespace().peekable();
            // Skip leading VAR=val env assignments and transparent wrappers (`cd`, `env`, `timeout <n>`).
            while let Some(&w) = words.peek() {
                if w.contains('=') && !w.starts_with('-') {
                    words.next();
                    continue;
                }
                if w == "env" {
                    words.next();
                    continue;
                }
                if w == "timeout" {
                    words.next();
                    let _ = words.next();
                    continue;
                }
                break;
            }
            let Some(head) = words.next() else {
                continue;
            };
            saw_segment = true;
            let bin = head.rsplit('/').next().unwrap_or(head);
            let allowed = match bin {
                "cat" | "sed" | "head" | "tail" | "ls" | "find" | "grep" | "rg" | "wc"
                | "file" | "stat" | "tree" | "pwd" | "echo" | "cd" | "sort" | "uniq" | "cut"
                | "awk" | "nl" | "basename" | "dirname" | "realpath" | "readlink" | "which"
                | "true" => true,
                "git" => matches!(
                    words.next(),
                    Some("status" | "log" | "diff" | "show" | "branch" | "ls-files" | "rev-parse")
                ),
                _ => false,
            };
            if !allowed {
                return false;
            }
        }
    }
    saw_segment
}

fn classify_step_activity(
    shared: &RadixSharedState,
    call: &ToolCallSpec,
    output: &ToolOutput,
) -> (bool, bool) {
    match call.name.as_str() {
        "read" => {
            if let Some(path) = call
                .arguments
                .get("path")
                .or_else(|| call.arguments.get("file_path"))
                .and_then(Value::as_str)
            {
                shared.record_file_read(path);
            }
            (true, false)
        }
        "ls" | "glob" | "audited_rg" | "ast_grep_wrapper" | "grep" | "fact_search"
        | "fact_get" | "fact_graph" | "asset_search" | "web_search" | "web_fetch"
        | "skill_load" | "tool_search" => (true, false),
        "write" | "edit" | "apply_patch" | "hashline_edit" => {
            if let Some(path) = call
                .arguments
                .get("path")
                .or_else(|| call.arguments.get("file_path"))
                .and_then(Value::as_str)
            {
                shared.clear_file_read(path);
            }
            (false, !output.is_error)
        }
        "python_repl" | "code_mode" | "mux_session" | "spawn_subagent" => (false, !output.is_error),
        "asset_write" | "fact_record" | "fact_revise" | "fact_feedback" => (false, false),
        "bash_pty" | "bash" | "shell" => {
            let cmd = call
                .arguments
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("");
            (is_pure_read_only_shell_command(cmd), false)
        }
        _ => (false, false),
    }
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

/// Parses structural `<rel_path>::<symbol>` or `code://<rel_path>#<symbol>` surface keys
/// into `(normalized_rel_path, identifier_token)` without any domain-specific hardcoding.
fn split_code_surface_key(surface: &str) -> Option<(String, String)> {
    let (raw_path, raw_sym) = if let Some(rest) = surface.strip_prefix("code://") {
        rest.split_once('#')?
    } else {
        surface.split_once("::")?
    };
    let clean_path = raw_path
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_owned();
    if clean_path.is_empty() || clean_path.contains("://") {
        return None;
    }
    let sym_tail = raw_sym
        .trim()
        .rsplit_once(':')
        .map_or(raw_sym.trim(), |(_, tail)| tail);
    let sym = sym_tail
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .to_owned();
    if sym.len() < 2 {
        return None;
    }
    Some((clean_path, sym))
}

pub(crate) fn contains_ident_token(haystack: &str, token: &str) -> bool {
    if token.is_empty() || haystack.len() < token.len() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(token) {
        let idx = start + rel;
        let end = idx + token.len();
        let left_ok = idx == 0
            || !matches!(bytes[idx - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_');
        let right_ok = end == bytes.len()
            || !matches!(bytes[end], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_');
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn normalize_tool_rel_path(raw: &str, work_dir: &Path) -> String {
    let trimmed = raw.trim();
    let p = Path::new(trimmed);
    if p.is_absolute() {
        if let Ok(stripped) = p.strip_prefix(work_dir) {
            return stripped.to_string_lossy().replace('\\', "/");
        }
        if let Ok(canon_wd) = std::fs::canonicalize(work_dir)
            && let Ok(canon_p) = std::fs::canonicalize(p)
            && let Ok(stripped) = canon_p.strip_prefix(&canon_wd)
        {
            return stripped.to_string_lossy().replace('\\', "/");
        }
    }
    trimmed
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_owned()
}

fn file_matches_inspected(entry_file: &str, inspected_rel: &str) -> bool {
    if inspected_rel.is_empty() || inspected_rel == "." {
        return true;
    }
    if entry_file == inspected_rel {
        return true;
    }
    if entry_file.starts_with(inspected_rel)
        && entry_file.as_bytes().get(inspected_rel.len()) == Some(&b'/')
    {
        return true;
    }
    // Backwards compatibility when a legacy surface recorded only the file basename.
    !entry_file.contains('/')
        && inspected_rel
            .rsplit('/')
            .next()
            .is_some_and(|base| base == entry_file)
}

/// Passively marks seeded code surfaces (`<file>::<sym>` / `code://<file>#<sym>`) as observed
/// when an inspection tool (`read`, `audited_rg`, `ast_grep_wrapper`, or non-empty `bash_pty`
/// inspection) actually returns the file's content containing the seeded symbol identifier.
fn extract_passive_code_coverage_signals(
    shared: &Arc<RadixSharedState>,
    tool_ctx: &ToolContext,
    call: &ToolCallSpec,
    output: &ToolOutput,
    signals: &mut ExtractedSignals,
) {
    if output.is_error {
        return;
    }
    let tool = call.name.as_str();
    let is_read = tool == "read";
    let is_search = matches!(tool, "audited_rg" | "ast_grep_wrapper");
    let is_shell = matches!(tool, "bash_pty" | "bash" | "shell");
    if !is_read && !is_search && !is_shell {
        return;
    }
    // Cap scanned text at 256 KiB for deterministic sub-millisecond observation.
    let hay = bounded_utf8_prefix(&output.content, 256 * 1024);
    if is_shell && hay.trim().len() < 40 {
        return;
    }

    let candidates: Vec<(String, String, String, String, String)> = shared.read_state(|state| {
        state
            .frontier
            .iter()
            .filter(|e| matches!(e.status, FrontierStatus::Unexplored | FrontierStatus::Reopened))
            .filter_map(|e| {
                let (file, sym) = split_code_surface_key(&e.surface)?;
                Some((
                    e.surface.clone(),
                    e.condition.clone(),
                    e.vantage.clone(),
                    file,
                    sym,
                ))
            })
            .collect()
    });
    if candidates.is_empty() {
        return;
    }

    let arg_path = str_field(&call.arguments, &["path", "file_path", "dir"])
        .map(|p| normalize_tool_rel_path(p, &tool_ctx.work_dir));
    let shell_cmd = if is_shell {
        str_field(&call.arguments, &["command", "cmd"]).unwrap_or("")
    } else {
        ""
    };

    for (surface, condition, vantage, entry_file, sym) in candidates {
        let path_matched = if is_read {
            arg_path
                .as_deref()
                .is_some_and(|p| file_matches_inspected(&entry_file, p))
        } else if is_search {
            let under_scope = arg_path
                .as_deref()
                .is_none_or(|p| file_matches_inspected(&entry_file, p));
            let base = entry_file.rsplit('/').next().unwrap_or(&entry_file);
            under_scope
                && (arg_path.as_deref() == Some(entry_file.as_str())
                    || hay.contains(&entry_file)
                    || hay.contains(base))
        } else {
            let base = entry_file.rsplit('/').next().unwrap_or(&entry_file);
            shell_cmd.contains(&entry_file)
                || (!entry_file.contains('/') && shell_cmd.contains(base))
                || (shell_cmd.contains(base) && hay.contains(&sym))
        };

        if path_matched && contains_ident_token(hay, &sym) {
            signals.observations.push(ObservedOutcome {
                surface,
                identity: "anonymous".to_owned(),
                condition,
                vantage,
                outcome_code: None,
                outcome_class: OutcomeClass::Success,
            });
        }
    }
}

fn merge_signals(dst: &mut ExtractedSignals, src: ExtractedSignals) {
    dst.surfaces.extend(src.surfaces);
    dst.identities.extend(src.identities);
    dst.observations.extend(src.observations);
    dst.reopens.extend(src.reopens);
    for (local_hp, remote_hp) in src.local_tunnels {
        match dst.local_tunnels.get_mut(&local_hp) {
            Some(existing) => {
                if remote_hp.is_some() {
                    *existing = remote_hp;
                }
            }
            None => {
                dst.local_tunnels.insert(local_hp, remote_hp);
            }
        }
    }
    dst.verified_assets.extend(src.verified_assets);
    dst.recall_cues.extend(src.recall_cues);
    if let Some(g) = src.reported_verified_goals {
        dst.reported_verified_goals = Some(dst.reported_verified_goals.map_or(g, |c| c.max(g)));
    }
    if let Some(t) = src.reported_target_goals {
        dst.reported_target_goals = Some(dst.reported_target_goals.map_or(t, |c| c.max(t)));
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

pub fn parse_frontier_status(raw: Option<&str>) -> FrontierStatus {
    match raw
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("reopened" | "reopen") => FrontierStatus::Reopened,
        Some("explored" | "closed" | "close" | "done" | "verified") => FrontierStatus::Explored,
        Some("blocked" | "block") => FrontierStatus::Blocked,
        Some("deferred" | "defer") => FrontierStatus::Deferred,
        _ => FrontierStatus::Unexplored,
    }
}

pub fn parse_reopen_trigger_value(val: &Value) -> Option<ReopenTrigger> {
    if let Ok(t) = serde_json::from_value::<ReopenTrigger>(val.clone()) {
        return Some(t);
    }
    let obj = val.as_object()?;
    let kind = obj
        .get("kind")
        .or_else(|| obj.get("trigger"))
        .and_then(Value::as_str)?
        .trim()
        .to_ascii_lowercase();
    match kind.as_str() {
        "new_identity" => {
            let identity_id = map_str(obj, &["identity_id", "identity", "id"])?.to_owned();
            Some(ReopenTrigger::NewIdentity { identity_id })
        }
        "new_vantage" => {
            let vantage = map_str(obj, &["vantage"])?.to_owned();
            Some(ReopenTrigger::NewVantage { vantage })
        }
        "new_secret_or_key" => {
            let key_id = map_str(obj, &["key_id", "key", "id"])?.to_owned();
            Some(ReopenTrigger::NewSecretOrKey { key_id })
        }
        "new_artifact" => {
            let artifact_ref = map_str(obj, &["artifact_ref", "artifact", "path"])?.to_owned();
            Some(ReopenTrigger::NewArtifact { artifact_ref })
        }
        "env_epoch_bump" => {
            let epoch_tag = map_str(obj, &["epoch_tag", "epoch", "tag"])?.to_owned();
            Some(ReopenTrigger::EnvEpochBump { epoch_tag })
        }
        _ => None,
    }
}

fn push_surface_or_obs(obj: &Map<String, Value>, surface: &str, cond: String, prio: u8, signals: &mut ExtractedSignals) {
    let vantage = obj
        .get("vantage")
        .and_then(Value::as_str)
        .map(normalize_vantage)
        .unwrap_or_default();
    let status = parse_frontier_status(obj.get("status").and_then(Value::as_str));
    if let Some(code) = obj.get("outcome_code").and_then(Value::as_u64).and_then(|c| u16::try_from(c).ok()) {
        let identity = obj.get("identity").and_then(Value::as_str).unwrap_or("anonymous").to_owned();
        signals.observations.push(ObservedOutcome {
            surface: surface.to_owned(), identity, condition: cond, vantage,
            outcome_code: Some(code), outcome_class: OutcomeClass::from_status_code(code),
        });
    } else {
        signals.surfaces.push(NewSurfaceSignal {
            surface: surface.to_owned(),
            condition: cond,
            vantage,
            priority: prio,
            status,
        });
    }
}

fn parse_sink_value(val: &Value, extractor_mode: ExtractorMode, signals: &mut ExtractedSignals) {
    let Some(obj) = val.as_object() else { return };
    if let Some(rt) = obj.get("reopen_trigger").and_then(parse_reopen_trigger_value) {
        let target_surface = map_str(obj, &["uri", "surface", "surface_key", "target"]).map(str::to_owned);
        signals.reopens.push(ReopenSignal {
            trigger: rt,
            target_surface,
        });
    }
    let kind = obj.get("record_kind").and_then(Value::as_str).unwrap_or("surface").trim().to_ascii_lowercase();
    match kind.as_str() {
        "reopen" => {
            let trigger = obj
                .get("reopen_trigger")
                .and_then(parse_reopen_trigger_value)
                .or_else(|| parse_reopen_trigger_value(val));
            if let Some(rt) = trigger {
                let target_surface = map_str(obj, &["uri", "surface", "surface_key", "target"]).map(str::to_owned);
                signals.reopens.push(ReopenSignal {
                    trigger: rt,
                    target_surface,
                });
            }
        }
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
                    surface: addr.to_owned(),
                    condition: "transport:lease".to_owned(),
                    vantage: String::new(),
                    priority: 85,
                    status: FrontierStatus::Unexplored,
                });
            }
        }
        "service_identity" | "observed_endpoint" => {
            if let Some(ep) = map_str(obj, &["endpoint", "host", "addr"]) {
                signals.surfaces.push(NewSurfaceSignal {
                    surface: ep.to_owned(),
                    condition: "service:endpoint".to_owned(),
                    vantage: String::new(),
                    priority: 80,
                    status: FrontierStatus::Unexplored,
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
        "defer" | "deferred" | "block" | "blocked" | "close" | "closed" | "explored" => {
            let default_status = match kind.as_str() {
                "defer" | "deferred" => FrontierStatus::Deferred,
                "block" | "blocked" => FrontierStatus::Blocked,
                _ => FrontierStatus::Explored,
            };
            let status = obj
                .get("status")
                .and_then(Value::as_str)
                .map(|s| parse_frontier_status(Some(s)))
                .unwrap_or(default_status);
            let uri_opt = map_str(obj, &["uri", "surface", "surface_key", "target"])
                .map(str::to_owned)
                .or_else(|| {
                    map_str(obj, &["surface_prefix", "prefix"]).map(|p| {
                        if p.ends_with('*') {
                            p.to_owned()
                        } else {
                            format!("{p}*")
                        }
                    })
                });
            if let Some(uri) = uri_opt {
                let vantage = obj
                    .get("vantage")
                    .and_then(Value::as_str)
                    .map(normalize_vantage)
                    .unwrap_or_default();
                let cond = obj
                    .get("condition")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        obj.get("dims")
                            .and_then(Value::as_array)
                            .and_then(|a| a.first())
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "default".to_owned());
                let prio = obj
                    .get("priority")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(0);
                signals.surfaces.push(NewSurfaceSignal {
                    surface: uri,
                    condition: cond,
                    vantage,
                    priority: prio,
                    status,
                });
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
            if let Some(uri) = map_str(obj, &["uri", "surface", "surface_key", "target"])
                .map(str::to_owned)
                .or_else(|| {
                    map_str(obj, &["surface_prefix", "prefix"]).map(|p| {
                        if p.ends_with('*') {
                            p.to_owned()
                        } else {
                            format!("{p}*")
                        }
                    })
                })
            {
                let prio = obj
                    .get("priority")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or_else(|| {
                        if obj.get("trust").and_then(Value::as_str) == Some("confirmed") { 85 } else { 75 }
                    });
                let cond = obj.get("condition").and_then(Value::as_str).map(str::to_owned)
                    .or_else(|| obj.get("dims").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "default".to_owned());
                push_surface_or_obs(obj, &uri, cond, prio, signals);
            }
        }
    }
}
