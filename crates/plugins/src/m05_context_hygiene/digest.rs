//! Deterministic compaction digest builder for `M05` (`ContextHygienePlugin`).
//!
//! Converts compacted message streams—including pure tool-call streams with zero assistant
//! prose—into a high-signal working-memory ledger (`~2k–4k` tokens) featuring:
//! - `tool_call_id`-paired action -> argument -> compact evidence fingerprint entries,
//! - Automatic folding of repeated empty polling calls (e.g. `mux_session` reads),
//! - A unified `[Spilled Artifacts Index]` parsing `[Spill: ...]`, legacy `[raw spill: ...]`,
//!   `[L1 offloaded ...]`, and `[Offloaded ...]` markers,
//! - Active `M04` Blackboard verified facts and `FrontierMatrix` coverage/negative-ledger snapshot.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use qioqio_core::{
    BlackboardEntry, BlackboardLayer, BlackboardQuery, BlackboardStore, ChatMessage, Role,
    ToolCallSpec,
};
use regex::Regex;

use crate::m14_frontier_ledger::governance::{
    ASSET_LEASE_KEY_PREFIX, AssetLeaseRecord, AssetStatus, PREFIX_DAMPING_KEY_PREFIX,
    is_entry_stale, load_prefix_damping_map,
};
use crate::m14_frontier_ledger::matrix::{
    FRONTIER_CELL_PREFIX, FrontierCell, FrontierCellState, FrontierMatrix,
};
use crate::m14_frontier_ledger::policy::{
    cell_tried_scope_keys, compute_effective_priority,
};
use crate::state_bridge::SpillRegistry;

const MAX_ARG_CHARS: usize = 120;
const MAX_RESULT_CHARS: usize = 180;
const MAX_TOOL_LEDGER_ITEMS: usize = 28;
const MAX_ASSISTANT_FINDINGS: usize = 10;
const MAX_ASSISTANT_HEAD_CHARS: usize = 180;
const MAX_ASSISTANT_TAIL_CHARS: usize = 360;
const MAX_USER_TURN_HEAD_CHARS: usize = 140;
const MAX_USER_TURN_TAIL_CHARS: usize = 100;
const MAX_COMPACTED_TURNS: usize = 8;
const MAX_INSPECTED_FILES: usize = 16;
const MAX_SPILL_INDEX_ITEMS: usize = 24;
const MAX_OBSERVED_ENDPOINTS: usize = 16;
const MAX_ENDPOINT_CHARS: usize = 96;
pub const MAX_AUTHORITATIVE_STATE_CHARS: usize = 3_600;

/// Wraps deterministic ledger/blackboard ground truth in an explicit `<authoritative_state>`
/// block stamped with UTC wall-clock time so post-compaction reasoning cannot hallucinate over
/// objective ledger state.
pub fn render_authoritative_state_block(anchor_body: &str, max_chars: usize) -> String {
    render_authoritative_state_block_with_mission(None, anchor_body, max_chars)
}

/// Wraps deterministic ledger/blackboard ground truth together with an optional untruncated
/// `<mission_anchors>` block so original task entities and constraints never fade across
/// multi-hop compactions.
pub fn render_authoritative_state_block_with_mission(
    mission_anchor: Option<&str>,
    anchor_body: &str,
    max_chars: usize,
) -> String {
    let trimmed = anchor_body.trim();
    let utc = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let clipped = head_chars_safe(trimmed, max_chars.max(128));
    let mission_block = mission_anchor
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| {
            if m.contains("<mission_anchors") && m.contains("</mission_anchors>") {
                format!("{m}\n")
            } else {
                format!("<mission_anchors immutable=\"true\">\n{m}\n</mission_anchors>\n")
            }
        })
        .unwrap_or_default();
    format!(
        "<authoritative_state utc=\"{utc}\" source=\"ledger_ground_truth\">\n{mission_block}[Blackboard Verified Facts & Frontier Progress]\n{clipped}\n</authoritative_state>"
    )
}

/// Formats the canonical cross-plugin (`M05` + `M13`) spill marker.
pub fn format_unified_spill_tag(path: &str, bytes: usize, lines: usize, hint: &str) -> String {
    let clean_hint = hint.trim();
    if clean_hint.is_empty() {
        format!("[Spill: {path} | {bytes}B | {lines}L | inspect via read/rg]")
    } else {
        format!("[Spill: {path} | {bytes}B | {lines}L | {clean_hint}]")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpillRef {
    pub path: String,
    pub detail: String,
}

fn head_chars_safe(s: &str, count: usize) -> String {
    s.chars().take(count).collect()
}

pub(crate) fn clip_head_and_tail(s: &str, head_chars: usize, tail_chars: usize) -> String {
    let total = s.chars().count();
    if total <= head_chars.saturating_add(tail_chars).saturating_add(8) {
        return s.to_owned();
    }
    let head: String = s.chars().take(head_chars).collect();
    let skip = total.saturating_sub(tail_chars);
    let tail: String = s.chars().skip(skip).collect();
    format!("{head} … {tail}")
}

struct CompactedTurnRecord {
    turn_no: usize,
    user_request: String,
    final_answer: Option<String>,
    tool_calls_count: usize,
}

fn compact_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn re_unified_spill() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\[Spill:\s*([^|\]]+?)\s*\|\s*([^\]]+)\]").expect("spill re"))
}

fn re_raw_spill() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\[raw\s+spill:\s*([^\s\])]+)(?:\s+([^\]]*))?\]").expect("raw spill re")
    })
}

fn re_l1_offloaded() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\[(?:L1\s+)?offloaded\s+([^\]]*?)\s+to\s+'([^']+)'\]")
            .expect("l1 offloaded re")
    })
}

/// Parses both the canonical `[Spill: ...]` tag and legacy `[raw spill: ...]` /
/// `[L1 offloaded ... to '...']` / `[Offloaded ... to '...']` references.
pub fn parse_spill_refs(content: &str) -> Vec<SpillRef> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    for cap in re_unified_spill().captures_iter(content) {
        let path = cap.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        let detail = cap.get(2).map(|m| m.as_str().trim()).unwrap_or("");
        if !path.is_empty() && seen.insert(path.to_owned()) {
            out.push(SpillRef {
                path: path.to_owned(),
                detail: head_chars_safe(&compact_ws(detail), 120),
            });
        }
    }
    for cap in re_raw_spill().captures_iter(content) {
        let path = cap.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        let detail = cap.get(2).map(|m| m.as_str().trim()).unwrap_or("");
        if !path.is_empty() && seen.insert(path.to_owned()) {
            out.push(SpillRef {
                path: path.to_owned(),
                detail: head_chars_safe(&compact_ws(detail), 120),
            });
        }
    }
    for cap in re_l1_offloaded().captures_iter(content) {
        let detail = cap.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        let path = cap.get(2).map(|m| m.as_str().trim()).unwrap_or("");
        if !path.is_empty() && seen.insert(path.to_owned()) {
            out.push(SpillRef {
                path: path.to_owned(),
                detail: head_chars_safe(&compact_ws(detail), 120),
            });
        }
    }
    out
}

fn str_arg<'a>(spec: &'a ToolCallSpec, key: &str) -> Option<&'a str> {
    spec.arguments
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Extracts a concise tool-type-aware argument summary (`<= 120` chars).
pub fn extract_tool_arg_summary(spec: &ToolCallSpec) -> Option<String> {
    let raw = match spec.name.as_str() {
        "bash" | "bash_pty" | "shell" => str_arg(spec, "command").map(str::to_owned),
        "mux_session" => {
            let mut parts = Vec::new();
            if let Some(action) = str_arg(spec, "action") {
                parts.push(action.to_owned());
            }
            if let Some(sid) = str_arg(spec, "session_id").or_else(|| str_arg(spec, "name")) {
                parts.push(format!("sid={sid}"));
            }
            if let Some(keys) = str_arg(spec, "keys").or_else(|| str_arg(spec, "command")) {
                parts.push(keys.to_owned());
            }
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        "read" | "write" | "edit" | "apply_patch" => {
            let mut s = str_arg(spec, "path")?.to_owned();
            if let Some(off) = spec.arguments.get("offset").and_then(serde_json::Value::as_u64) {
                s.push_str(&format!(" @{off}"));
            }
            Some(s)
        }
        "audited_rg" | "ast_grep_wrapper" | "grep" | "glob" => {
            let pat = str_arg(spec, "pattern").or_else(|| str_arg(spec, "query"));
            let path = str_arg(spec, "path").or_else(|| str_arg(spec, "glob"));
            match (pat, path) {
                (Some(p), Some(dir)) => Some(format!("{p} in {dir}")),
                (Some(p), None) => Some(p.to_owned()),
                (None, Some(dir)) => Some(dir.to_owned()),
                (None, None) => None,
            }
        }
        "ls" => {
            let mut s = str_arg(spec, "path").unwrap_or(".").to_owned();
            if let Some(depth) = spec.arguments.get("depth").and_then(serde_json::Value::as_u64) {
                s.push_str(&format!(" depth={depth}"));
            }
            Some(s)
        }
        name if name.starts_with("bb_")
            || matches!(
                name,
                "pump_frontier_wave" | "seed_code_surfaces" | "spawn_subagent"
            ) =>
        {
            let mut parts = Vec::new();
            for k in ["key", "name", "surface_key", "target", "role", "root_path"] {
                if let Some(v) = str_arg(spec, k) {
                    parts.push(format!("{k}={v}"));
                }
            }
            if let Some(c) = spec.arguments.get("concurrency").and_then(serde_json::Value::as_u64) {
                parts.push(format!("concurrency={c}"));
            }
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        _ => ["command", "path", "key", "pattern", "url", "query"]
            .into_iter()
            .find_map(|k| str_arg(spec, k).map(str::to_owned)),
    }?;
    let single = compact_ws(&raw);
    (!single.is_empty()).then(|| head_chars_safe(&single, MAX_ARG_CHARS))
}

fn is_empty_poll_output(tool_name: &str, content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return matches!(tool_name, "mux_session" | "wait_subagent" | "bash_pty");
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(tool_name, "mux_session" | "wait_subagent")
        && (lower.contains("no new output")
            || lower.contains("(no output)")
            || lower.starts_with("[δ = 0]")
            || lower.starts_with("[Δ = 0]".to_ascii_lowercase().as_str())
            || lower == "ok")
}

fn extract_exit_or_http_tag(content: &str) -> Option<String> {
    let mut tags = Vec::new();
    for line in content.lines().take(8) {
        let t = line.trim();
        if (t.contains("[exit ") || t.contains("[exit_code:") || t.contains("[timed out"))
            && let Some(start) = t.find('[')
            && let Some(end) = t[start..].find(']')
        {
            tags.push(t[start..=start + end].to_owned());
        }
        if t.starts_with("[HTTP ") || t.starts_with("HTTP/1.") || t.starts_with("HTTP/2") {
            tags.push(head_chars_safe(t, 40));
        }
    }
    if tags.is_empty() {
        None
    } else {
        tags.dedup();
        Some(tags.into_iter().take(2).collect::<Vec<_>>().join(" "))
    }
}

/// Domain-agnostic syntactic high-signal line selector: prefers RFC/key-value header lines
/// (`Key: value`), protocol status lines, filesystem paths, and standard diagnostic lines
/// without any domain-specific keyword wordlists.
fn is_high_signal_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some((key, rest)) = trimmed.split_once(':') {
        let key_t = key.trim();
        if !key_t.is_empty()
            && key_t.len() <= 24
            && key_t
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && key_t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            && !rest.trim().is_empty()
        {
            return true;
        }
    }
    if trimmed.starts_with("HTTP/")
        || trimmed.starts_with('/')
        || trimmed.starts_with("./")
    {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    const GENERIC_DIAGNOSTICS: &[&str] = &[
        "error",
        "fatal",
        "panic",
        "failed",
        "denied",
        "warning",
        "timeout",
        "exit_code",
    ];
    GENERIC_DIAGNOSTICS.iter().any(|kw| lower.contains(kw))
}

/// Extracts a compact evidence fingerprint (`<= 180` chars) from a tool output.
pub fn extract_result_fingerprint(content: &str) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(tag) = extract_exit_or_http_tag(content) {
        parts.push(tag);
    }

    let mut meaningful: Vec<&str> = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line == "----"
            || line == "---"
            || line.starts_with("[Spill:")
            || line.starts_with("[raw spill:")
            || line.starts_with("[Raw spill:")
            || line.starts_with("[L1 offloaded")
            || line.starts_with("Use read tool on '")
        {
            continue;
        }
        if line.starts_with("command: ok (") && line.ends_with(']') {
            continue;
        }
        meaningful.push(line);
    }

    let mut picked: Vec<&str> = Vec::new();
    for &line in &meaningful {
        if is_high_signal_line(line) && !picked.contains(&line) {
            picked.push(line);
            if picked.len() >= 2 {
                break;
            }
        }
    }
    if picked.is_empty() {
        if let Some(&first) = meaningful.first() {
            picked.push(first);
        }
        if meaningful.len() > 2
            && let Some(&last) = meaningful.last()
            && !picked.contains(&last)
        {
            picked.push(last);
        }
    }

    for line in picked {
        parts.push(head_chars_safe(&compact_ws(line), 110));
    }
    if parts.is_empty() {
        None
    } else {
        Some(head_chars_safe(&parts.join(" | "), MAX_RESULT_CHARS))
    }
}

fn format_bb_value_compact(entry: &BlackboardEntry) -> String {
    if entry.key.starts_with(ASSET_LEASE_KEY_PREFIX)
        && let Ok(asset) = serde_json::from_value::<AssetLeaseRecord>(entry.value.clone())
    {
        return format!(
            "asset[{}]: {} = {} ({:?})",
            asset.kind, asset.id, asset.handle, asset.status
        );
    }
    let val = match &entry.value {
        serde_json::Value::String(s) => compact_ws(s),
        other => other.to_string(),
    };
    format!("{}: {}", entry.key, head_chars_safe(&val, 140))
}

/// Builds a compact snapshot of active `M04` verified facts and `FrontierMatrix` progress/closed ledger.
pub(crate) async fn render_blackboard_snapshot(store: &dyn BlackboardStore) -> Option<String> {
    let core = store
        .list(BlackboardQuery {
            layer: Some(BlackboardLayer::Core),
            top_k: 24,
            ..Default::default()
        })
        .await
        .unwrap_or_default();
    let working = store
        .list(BlackboardQuery {
            layer: Some(BlackboardLayer::Working),
            top_k: 64,
            ..Default::default()
        })
        .await
        .unwrap_or_default();

    let active_core: Vec<String> = core
        .iter()
        .filter(|e| !is_entry_stale(e))
        .filter(|e| {
            if e.key.starts_with(ASSET_LEASE_KEY_PREFIX)
                && let Ok(asset) = serde_json::from_value::<AssetLeaseRecord>(e.value.clone())
            {
                return asset.status == AssetStatus::Active;
            }
            true
        })
        .take(12)
        .map(format_bb_value_compact)
        .collect();

    let mut frontier_cells = Vec::new();
    for entry in &working {
        if entry.key.starts_with(PREFIX_DAMPING_KEY_PREFIX) {
            continue;
        }
        if entry.key.starts_with(FRONTIER_CELL_PREFIX)
            && let Ok(cell) = serde_json::from_value::<FrontierCell>(entry.value.clone())
        {
            frontier_cells.push(cell);
        }
    }

    let prefix_map = load_prefix_damping_map(store).await.unwrap_or_default();
    let summary = FrontierMatrix::summary(store).await.ok();
    let has_frontier = summary.as_ref().is_some_and(|s| s.total > 0);
    if active_core.is_empty() && !has_frontier {
        return None;
    }

    let mut lines = Vec::new();
    if let Some(s) = summary
        && s.total > 0
    {
        lines.push(format!(
            "FrontierMatrix progress: {}/{} covered (verified={}, hard_closed={}, scoped_tried={}, expandable_scoped={}, remaining_high_prio={})",
            s.covered,
            s.total,
            s.verified,
            s.hard_closed,
            s.scoped_tried,
            s.expandable_scoped_tried,
            s.high_priority_remaining
        ));
    }
    for fact in active_core {
        lines.push(format!("- {fact}"));
    }

    let hard_closed_ledger: Vec<String> = frontier_cells
        .iter()
        .filter_map(|c| match &c.state {
            FrontierCellState::HardClosed { evidence_event_id } => Some(format!(
                "- [HardClosed] {} [{}] (proof={}): ev={}",
                c.surface_key,
                c.dimension,
                c.closure_proof.as_str(),
                evidence_event_id
            )),
            _ => None,
        })
        .take(10)
        .collect();
    if !hard_closed_ledger.is_empty() {
        lines.push("HardClosed Surfaces (with closure proof):".to_owned());
        lines.extend(hard_closed_ledger);
    }

    // Objectively fold ScopedTried entries without asserting false tombstones:
    // state only which subsets were tried and their decayed scheduling priority.
    let mut scoped_entries: Vec<(f64, String)> = frontier_cells
        .iter()
        .filter_map(|c| match &c.state {
            FrontierCellState::ScopedTried {
                attempts,
                expandable,
                ..
            } => {
                let prio = compute_effective_priority(c, &prefix_map);
                let tried_keys = cell_tried_scope_keys(c);
                let scope_str = if tried_keys.is_empty() {
                    "scoped".to_owned()
                } else {
                    head_chars_safe(&tried_keys.join(", "), 96)
                };
                let count = (*attempts).max(c.zero_gain_streak).max(1);
                let line = if c.zero_gain_streak > 0 {
                    format!(
                        "- [ScopedTried ×{count} on {}/{} | tried: {scope_str} | 0 variance -> priority decayed to {prio:.4}, deferred behind uncovered surfaces]",
                        c.surface_key, c.dimension
                    )
                } else {
                    format!(
                        "- [ScopedTried ×{count} on {}/{} | tried: {scope_str} | signal observed -> priority {prio:.2}, expandable={expandable}]",
                        c.surface_key, c.dimension
                    )
                };
                Some((prio, line))
            }
            _ => None,
        })
        .collect();
    scoped_entries.sort_by(|(pa, la), (pb, lb)| pb.total_cmp(pa).then_with(|| la.cmp(lb)));
    if !scoped_entries.is_empty() {
        lines.push("ScopedTried Coverage Ledger (subsets tested; expandable in Phase 2):".to_owned());
        lines.extend(scoped_entries.into_iter().take(10).map(|(_, l)| l));
    }
    Some(lines.join("\n"))
}

/// Extracts a normalized target endpoint token (e.g. `http://host:port/path` without query)
/// from a shell/tool argument summary for folding consecutive zero-variance probe retries.
fn extract_probe_target_key(arg_summary: Option<&str>) -> Option<String> {
    let raw = arg_summary?;
    for tok in raw.split_whitespace() {
        let cleaned = tok.trim_matches(|c: char| matches!(c, '\'' | '"' | '(' | ')' | ',' | ';'));
        if cleaned.starts_with("http://") || cleaned.starts_with("https://") {
            let base = cleaned.split(['?', '#']).next().unwrap_or(cleaned);
            if !base.is_empty() {
                return Some(base.to_owned());
            }
        }
    }
    None
}

struct PendingProbeStreak {
    target_key: String,
    fingerprint: String,
    rendered_lines: Vec<String>,
}

fn flush_probe_streak(pending: &mut Option<PendingProbeStreak>, out: &mut Vec<String>) {
    let Some(streak) = pending.take() else {
        return;
    };
    if streak.rendered_lines.len() >= 3 {
        out.push(format!(
            "- [ScopedTried ×{} on {}/probe | tried: {} repeated invocations | 0 variance -> deferred behind uncovered surfaces]",
            streak.rendered_lines.len(),
            streak.target_key,
            streak.rendered_lines.len()
        ));
    } else {
        out.extend(streak.rendered_lines);
    }
}

/// Builds the full deterministic compaction summary body (excluding sticky goal/pinned header).
pub async fn build_compaction_digest(
    messages: &[ChatMessage],
    pinned_count: usize,
    sticky_goal: Option<&str>,
    blackboard: &dyn BlackboardStore,
) -> String {
    build_compaction_digest_with_anchors(messages, pinned_count, sticky_goal, blackboard, &[]).await
}

/// Builds the full deterministic compaction summary body, embedding `DigestAnchorProvider`
/// snapshots (`<= 300` tokens each) at the header when present.
pub async fn build_compaction_digest_with_anchors(
    messages: &[ChatMessage],
    pinned_count: usize,
    sticky_goal: Option<&str>,
    blackboard: &dyn BlackboardStore,
    provider_anchors: &[String],
) -> String {
    build_compaction_digest_full(
        messages,
        pinned_count,
        sticky_goal,
        blackboard,
        provider_anchors,
        None,
    )
    .await
}

/// Builds the deterministic compaction summary body using a strongly typed [`SpillRegistry`]
/// when provided (zero regex parsing of display text; spoofed `[Spill: ...]` literals inside
/// stdout are completely ignored).
pub async fn build_compaction_digest_full(
    messages: &[ChatMessage],
    pinned_count: usize,
    sticky_goal: Option<&str>,
    blackboard: &dyn BlackboardStore,
    provider_anchors: &[String],
    spill_registry: Option<&SpillRegistry>,
) -> String {
    build_compaction_digest_inner(
        messages,
        pinned_count,
        sticky_goal,
        blackboard,
        provider_anchors,
        spill_registry,
        true,
    )
    .await
}

pub(crate) async fn build_compaction_digest_without_bb_section(
    messages: &[ChatMessage],
    pinned_count: usize,
    sticky_goal: Option<&str>,
    blackboard: &dyn BlackboardStore,
    spill_registry: Option<&SpillRegistry>,
) -> String {
    build_compaction_digest_inner(
        messages,
        pinned_count,
        sticky_goal,
        blackboard,
        &[],
        spill_registry,
        false,
    )
    .await
}

async fn build_compaction_digest_inner(
    messages: &[ChatMessage],
    pinned_count: usize,
    sticky_goal: Option<&str>,
    blackboard: &dyn BlackboardStore,
    provider_anchors: &[String],
    spill_registry: Option<&SpillRegistry>,
    include_bb_section: bool,
) -> String {
    let primary_prompt = messages
        .iter()
        .find(|m| m.role == Role::User)
        .map(|m| head_chars_safe(m.content.trim(), 300))
        .or_else(|| sticky_goal.map(|g| head_chars_safe(g.trim(), 300)))
        .unwrap_or_else(|| "(none)".to_owned());

    let mut call_meta: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    let mut tool_ledger: Vec<String> = Vec::new();
    let mut spill_index: Vec<String> = Vec::new();
    let mut seen_spill_paths: BTreeSet<String> = BTreeSet::new();
    let mut observed_endpoints: Vec<String> = Vec::new();
    let mut seen_endpoints: BTreeSet<String> = BTreeSet::new();
    let mut mutated_files: Vec<String> = Vec::new();
    let mut seen_mutated_files: BTreeSet<String> = BTreeSet::new();
    let mut inspected_files: BTreeMap<String, (usize, Option<u64>)> = BTreeMap::new();
    let mut compacted_turns: Vec<CompactedTurnRecord> = Vec::new();
    let mut final_assistant_answers: Vec<String> = Vec::new();
    let mut progress_assistant_notes: Vec<String> = Vec::new();

    // Consecutive empty-poll fold state: (tool_name, arg_hint, count)
    let mut pending_poll: Option<(String, Option<String>, usize)> = None;
    // Consecutive zero-variance repeated probe fold state on the same target endpoint.
    let mut pending_probe: Option<PendingProbeStreak> = None;
    let flush_poll = |pending: &mut Option<(String, Option<String>, usize)>, out: &mut Vec<String>| {
        if let Some((tname, arg, cnt)) = pending.take() {
            let arg_part = arg.map(|a| format!(" ({a})")).unwrap_or_default();
            if cnt > 1 {
                out.push(format!("- {tname}{arg_part} -> polled {cnt}x, no new output"));
            } else {
                out.push(format!("- {tname}{arg_part} -> no new output"));
            }
        }
    };

    for msg in messages {
        match msg.role {
            Role::User => {
                if msg.plugin_context_source().is_some() {
                    continue;
                }
                let compact_req = compact_ws(msg.content.trim());
                if !compact_req.is_empty() {
                    let turn_no = compacted_turns.len() + 1;
                    compacted_turns.push(CompactedTurnRecord {
                        turn_no,
                        user_request: clip_head_and_tail(
                            &compact_req,
                            MAX_USER_TURN_HEAD_CHARS,
                            MAX_USER_TURN_TAIL_CHARS,
                        ),
                        final_answer: None,
                        tool_calls_count: 0,
                    });
                }
            }
            Role::Assistant => {
                if let Some(turn) = compacted_turns.last_mut() {
                    turn.tool_calls_count = turn.tool_calls_count.saturating_add(msg.tool_calls.len());
                }
                for tc in &msg.tool_calls {
                    let arg = extract_tool_arg_summary(tc);
                    if let Some(ref a) = arg {
                        collect_observed_endpoints(a, &mut observed_endpoints, &mut seen_endpoints);
                    }
                    if matches!(
                        tc.name.as_str(),
                        "write" | "edit" | "apply_patch" | "hashline_edit"
                    ) && let Some(path) = str_arg(tc, "path").or_else(|| str_arg(tc, "file_path"))
                    {
                        let p = head_chars_safe(path, 140);
                        if seen_mutated_files.insert(p.clone()) {
                            mutated_files.push(p);
                        }
                    } else if tc.name == "read"
                        && let Some(path) = str_arg(tc, "path").or_else(|| str_arg(tc, "file_path"))
                    {
                        let p = head_chars_safe(path, 140);
                        let off = tc
                            .arguments
                            .get("offset")
                            .and_then(serde_json::Value::as_u64);
                        let lim = tc
                            .arguments
                            .get("limit")
                            .and_then(serde_json::Value::as_u64);
                        let end_hint = match (off, lim) {
                            (Some(o), Some(l)) => Some(o.saturating_add(l)),
                            (Some(o), None) => Some(o),
                            (None, Some(l)) => Some(l),
                            (None, None) => None,
                        };
                        inspected_files
                            .entry(p)
                            .and_modify(|(cnt, max_end)| {
                                *cnt = cnt.saturating_add(1);
                                if let Some(eh) = end_hint {
                                    *max_end = Some(max_end.map_or(eh, |cur| cur.max(eh)));
                                }
                            })
                            .or_insert((1, end_hint));
                    }
                    call_meta.insert(tc.call_id.as_str().to_owned(), (tc.name.clone(), arg));
                }
                collect_observed_endpoints(
                    &msg.content,
                    &mut observed_endpoints,
                    &mut seen_endpoints,
                );
                let compact_text = compact_ws(msg.content.trim());
                if !compact_text.is_empty() {
                    let snippet = clip_head_and_tail(
                        &compact_text,
                        MAX_ASSISTANT_HEAD_CHARS,
                        MAX_ASSISTANT_TAIL_CHARS,
                    );
                    if msg.tool_calls.is_empty() {
                        if let Some(turn) = compacted_turns.last_mut() {
                            turn.final_answer = Some(snippet.clone());
                        }
                        final_assistant_answers.push(format!("- [Delivered] {snippet}"));
                    } else {
                        progress_assistant_notes.push(format!("- {snippet}"));
                    }
                }
            }
            Role::Tool => {
                let id_key = msg.tool_call_id.as_ref().map(qioqio_core::ToolCallId::as_str);
                let (tool_name, arg_opt) = id_key
                    .and_then(|id| call_meta.get(id))
                    .map(|(n, a)| (n.as_str(), a.clone()))
                    .unwrap_or_else(|| (msg.tool_name.as_deref().unwrap_or("tool"), None));

                let spills: Vec<SpillRef> = if let Some(reg) = spill_registry {
                    id_key
                        .and_then(|id| reg.get_by_tool_call_id(id))
                        .map(|rec| {
                            let detail = if rec.physical_hint.is_empty() {
                                format!("{}B | {}L", rec.byte_len, rec.line_count)
                            } else {
                                format!(
                                    "{}B | {}L | {}",
                                    rec.byte_len, rec.line_count, rec.physical_hint
                                )
                            };
                            vec![SpillRef {
                                path: rec.path.to_string_lossy().replace('\\', "/"),
                                detail,
                            }]
                        })
                        .unwrap_or_default()
                } else {
                    parse_spill_refs(&msg.content)
                };
                for sp in &spills {
                    if seen_spill_paths.insert(sp.path.clone()) {
                        let caller = match &arg_opt {
                            Some(a) => format!("{tool_name}({a})"),
                            None => tool_name.to_owned(),
                        };
                        let detail_part = if sp.detail.is_empty() {
                            String::new()
                        } else {
                            format!(" | {}", sp.detail)
                        };
                        spill_index.push(format!("- {} <- {}{}", sp.path, caller, detail_part));
                    }
                }

                if spills.is_empty() && is_empty_poll_output(tool_name, &msg.content) {
                    flush_probe_streak(&mut pending_probe, &mut tool_ledger);
                    let same = pending_poll
                        .as_ref()
                        .is_some_and(|(n, a, _)| n == tool_name && *a == arg_opt);
                    if same {
                        if let Some((_, _, cnt)) = pending_poll.as_mut() {
                            *cnt += 1;
                        }
                    } else {
                        flush_poll(&mut pending_poll, &mut tool_ledger);
                        pending_poll = Some((tool_name.to_owned(), arg_opt, 1));
                    }
                    continue;
                }

                flush_poll(&mut pending_poll, &mut tool_ledger);
                let target_key_opt = extract_probe_target_key(arg_opt.as_deref());
                let arg_part = arg_opt.map(|a| format!(" ({a})")).unwrap_or_default();
                let mut evidence_parts = Vec::new();
                let fp_opt = extract_result_fingerprint(&msg.content);
                if let Some(fp) = &fp_opt {
                    evidence_parts.push(fp.clone());
                }
                if let Some(first_spill) = spills.first() {
                    evidence_parts.push(format!("[Spill: {}]", first_spill.path));
                }
                let result_part = if evidence_parts.is_empty() {
                    String::new()
                } else {
                    format!(" -> {}", evidence_parts.join(" "))
                };
                let line = format!("- {tool_name}{arg_part}{result_part}");

                if spills.is_empty()
                    && let Some(target_key) = target_key_opt
                    && let Some(fp) = fp_opt
                {
                    let continues = pending_probe
                        .as_ref()
                        .is_some_and(|s| s.target_key == target_key && s.fingerprint == fp);
                    if continues {
                        if let Some(streak) = pending_probe.as_mut() {
                            streak.rendered_lines.push(line);
                        }
                    } else {
                        flush_probe_streak(&mut pending_probe, &mut tool_ledger);
                        pending_probe = Some(PendingProbeStreak {
                            target_key,
                            fingerprint: fp,
                            rendered_lines: vec![line],
                        });
                    }
                } else {
                    flush_probe_streak(&mut pending_probe, &mut tool_ledger);
                    tool_ledger.push(line);
                }
            }
            Role::System => {}
        }
    }
    flush_poll(&mut pending_poll, &mut tool_ledger);
    flush_probe_streak(&mut pending_probe, &mut tool_ledger);

    let tools_section = if tool_ledger.is_empty() {
        "(none)".to_owned()
    } else {
        tool_ledger
            .into_iter()
            .rev()
            .take(MAX_TOOL_LEDGER_ITEMS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n")
    };

    let spills_section = if spill_index.is_empty() {
        None
    } else {
        let kept: Vec<String> = spill_index
            .into_iter()
            .rev()
            .take(MAX_SPILL_INDEX_ITEMS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        Some(kept.join("\n"))
    };

    // Prioritize final delivered assistant answers over mid-turn tool-prelude notes so real
    // conclusions are never drowned out by "Let me inspect..." chatter.
    let combined_findings: Vec<String> = if final_assistant_answers.is_empty() {
        progress_assistant_notes
            .into_iter()
            .rev()
            .take(MAX_ASSISTANT_FINDINGS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    } else {
        let kept_finals: Vec<String> = final_assistant_answers
            .into_iter()
            .rev()
            .take(MAX_ASSISTANT_FINDINGS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let remaining_slots = MAX_ASSISTANT_FINDINGS.saturating_sub(kept_finals.len());
        let mut out = Vec::with_capacity(kept_finals.len() + remaining_slots);
        if remaining_slots > 0 {
            let tail_notes: Vec<String> = progress_assistant_notes
                .into_iter()
                .rev()
                .take(remaining_slots)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            out.extend(tail_notes);
        }
        out.extend(kept_finals);
        out
    };
    let findings_section = if combined_findings.is_empty() {
        "(none)".to_owned()
    } else {
        combined_findings.join("\n")
    };

    let turns_section = if compacted_turns.is_empty() {
        None
    } else {
        let total = compacted_turns.len();
        let skip = total.saturating_sub(MAX_COMPACTED_TURNS);
        let mut lines = Vec::new();
        if skip > 0 {
            lines.push(format!("(earlier {skip} compacted user turns omitted)"));
        }
        for turn in compacted_turns.into_iter().skip(skip) {
            if let Some(answer) = turn.final_answer {
                lines.push(format!(
                    "- Turn {} [Completed — DO NOT RE-RUN]: User: \"{}\" | Delivered: {}",
                    turn.turn_no, turn.user_request, answer
                ));
            } else if turn.tool_calls_count > 0 {
                lines.push(format!(
                    "- Turn {} [Executed {} tool call(s), no final reply yet]: User: \"{}\"",
                    turn.turn_no, turn.tool_calls_count, turn.user_request
                ));
            } else {
                lines.push(format!(
                    "- Turn {} [Prior User Turn]: \"{}\"",
                    turn.turn_no, turn.user_request
                ));
            }
        }
        Some(lines.join("\n"))
    };

    let bb_section = if !include_bb_section {
        None
    } else if !provider_anchors.is_empty() {
        Some(provider_anchors.join("\n\n"))
    } else {
        render_blackboard_snapshot(blackboard).await
    };

    let mut sections = vec![format!(
        "Compacted {} messages | Active pinned constraints: {}",
        messages.len(),
        pinned_count
    )];
    // Emit `[Primary Task]` only for standalone `build_compaction_digest*` callers; inside
    // `M05::pre_compact` (`include_bb_section == false`), active sticky goals are already emitted
    // once in the sticky header / `<mission_anchors>` and multi-turn sessions use
    // `[Compacted User Turns & Completion Status]` instead of repeating Turn 1 verbatim.
    if include_bb_section {
        sections.push(format!("[Primary Task]\n{primary_prompt}"));
    }
    if let Some(turns_body) = turns_section {
        sections.push(format!(
            "[Compacted User Turns & Completion Status]\n{turns_body}"
        ));
    }
    if let Some(bb) = bb_section {
        sections.push(format!("[Blackboard Verified Facts & Frontier Progress]\n{bb}"));
    }
    if !observed_endpoints.is_empty() {
        let ep_body = observed_endpoints
            .into_iter()
            .map(|ep| format!("- {ep}"))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("[Observed Endpoints & Handles]\n{ep_body}"));
    }
    if !mutated_files.is_empty() {
        let files_body = mutated_files
            .into_iter()
            .rev()
            .take(20)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|p| format!("- {p}"))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("[Workspace Modified Files]\n{files_body}"));
    }
    if !inspected_files.is_empty() {
        let mut ranked: Vec<(String, usize, Option<u64>)> = inspected_files
            .into_iter()
            .map(|(p, (cnt, end_hint))| (p, cnt, end_hint))
            .collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(MAX_INSPECTED_FILES);
        let mut lines = vec![
            "(Avoid re-reading unchanged files from line 1; persist key notes via `asset_write` or read only specific untested line ranges.)".to_owned(),
        ];
        for (path, cnt, end_hint) in ranked {
            match end_hint {
                Some(eh) => lines.push(format!("- {path} (read {cnt}x, up to line ~{eh})")),
                None => lines.push(format!("- {path} (read {cnt}x)")),
            }
        }
        sections.push(format!("[Already Inspected Files]\n{}", lines.join("\n")));
    }
    sections.push(format!(
        "[Executed Tools & Offloaded Paths]\n{tools_section}"
    ));
    if let Some(sp) = spills_section {
        sections.push(format!("[Spilled Artifacts Index]\n{sp}"));
    }
    sections.push(format!("[Latest Assistant Findings]\n{findings_section}"));
    sections.join("\n\n")
}

/// Domain-agnostic extractor that retains concrete URLs (path + parameter keys, stripping long
/// query values) and `IPv4:port` network endpoints seen across compacted messages so early
/// verified hosts/routes are not lost behind the trailing tool ledger window.
fn collect_observed_endpoints(
    text: &str,
    out: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
) {
    if out.len() >= MAX_OBSERVED_ENDPOINTS || text.is_empty() {
        return;
    }
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    static IP_PORT_RE: OnceLock<Regex> = OnceLock::new();
    let url_re = URL_RE.get_or_init(|| {
        Regex::new(r#"(?i)\b(?:https?|wss?)://[A-Za-z0-9.\-:\[\]]+(?:/[^\s"'`<>()\[\]{}\\]*)?"#)
            .expect("valid URL regex")
    });
    let ip_port_re = IP_PORT_RE.get_or_init(|| {
        Regex::new(r"\b((?:\d{1,3}\.){3}\d{1,3}):(\d{1,5})\b").expect("valid ip:port regex")
    });

    for m in url_re.find_iter(text) {
        if out.len() >= MAX_OBSERVED_ENDPOINTS {
            return;
        }
        let raw = m
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"']);
        let normalized = normalize_endpoint_url(raw);
        if !normalized.is_empty() && seen.insert(normalized.clone()) {
            out.push(normalized);
        }
    }
    for cap in ip_port_re.captures_iter(text) {
        if out.len() >= MAX_OBSERVED_ENDPOINTS {
            return;
        }
        let ip = &cap[1];
        let port: u32 = cap[2].parse().unwrap_or(0);
        let valid_ip = ip.split('.').all(|oct| oct.parse::<u8>().is_ok());
        if valid_ip && (1..=65535).contains(&port) {
            let ep = format!("{ip}:{port}");
            let already_in_url = seen.iter().any(|u| u.contains(&ep));
            if !already_in_url && seen.insert(ep.clone()) {
                out.push(ep);
            }
        }
    }
}

fn normalize_endpoint_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let compact = if let Some((base, query)) = trimmed.split_once('?') {
        let mut keys = Vec::new();
        for pair in query.split('&').take(4) {
            if let Some((k, _)) = pair.split_once('=') {
                let k = k.trim();
                if !k.is_empty() && k.len() <= 32 {
                    keys.push(format!("{k}="));
                }
            }
        }
        if keys.is_empty() {
            base.to_owned()
        } else {
            format!("{base}?{}", keys.join("&"))
        }
    } else {
        trimmed.to_owned()
    };
    head_chars_safe(&compact, MAX_ENDPOINT_CHARS)
}
