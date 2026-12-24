//! Domain-agnostic imprint signal matching, message sanitization, and ephemeral tail rendering.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use qioqio_core::{ChatMessage, Role, ToolSpec, fnv1a_hex};
use regex::Regex;
use serde_json::Value;

use crate::m11_multi_agent_orchestrator::step_activity::{
    DEFAULT_ACTIVITY_WINDOW_SIZE, OutputStructureSig, StepActivityMonitor, ToolStepObservation,
    compute_output_structure_sig,
};

use super::ImprintToolOutcome;

/// Computes the effective set of visible tool names from `ModelHookContext` (`tools` + `visible_tool_mask`).
/// Returns `None` only when neither a mask nor any tool specs are provided.
pub fn effective_visible_tool_names(
    tools: &[ToolSpec],
    visible_tool_mask: Option<&BTreeSet<String>>,
) -> Option<BTreeSet<String>> {
    match visible_tool_mask {
        Some(mask) => {
            if tools.is_empty() {
                Some(mask.clone())
            } else {
                Some(
                    tools
                        .iter()
                        .filter(|t| mask.contains(&t.name))
                        .map(|t| t.name.clone())
                        .collect(),
                )
            }
        }
        None => {
            if tools.is_empty() {
                None
            } else {
                Some(
                    tools
                        .iter()
                        .filter(|t| !t.deferred)
                        .map(|t| t.name.clone())
                        .collect(),
                )
            }
        }
    }
}

/// Appends non-empty dynamic blocks as a single coalesced ephemeral tail onto the trailing
/// `Role::User` message (or pushes one merged `ChatMessage::user` when the last message is not
/// `Role::User`). Never mutates `Role::System` or earlier messages (`PrefixStabilityGuard` epoch 0).
pub fn append_ephemeral_tail(messages: &mut Vec<ChatMessage>, blocks: &[String]) {
    let payload: Vec<&str> = blocks
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if payload.is_empty() {
        return;
    }
    let suffix = payload.join("\n");
    if let Some(last) = messages.last_mut()
        && matches!(last.role, Role::User)
        && last.plugin_context_source().is_none()
    {
        if !last.content.is_empty() && !last.content.ends_with('\n') {
            last.content.push('\n');
        }
        last.content.push_str(&suffix);
    } else {
        messages.push(ChatMessage::user(suffix));
    }
}

/// Appends non-empty dynamic blocks as a dedicated append-only [`ChatMessage::plugin_context`]
/// tail message so `HarnessEngine` persists them verbatim into conversation history and
/// `EventLog`, keeping Sliding Window Attention (SWA) and prefix KV caches monotonic across
/// turns and `--resume`.
pub fn append_persistent_plugin_tail(
    messages: &mut Vec<ChatMessage>,
    source: &str,
    blocks: &[String],
) {
    let payload: Vec<&str> = blocks
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if payload.is_empty() {
        return;
    }
    messages.push(ChatMessage::plugin_context(source, payload.join("\n")));
}

/// Returns `true` when `content` is a persisted internal plugin context block (`M13`/`M15`/`M16`/
/// `M11`) that must not self-trigger `M02` context regexes or explicit skill mentions.
pub fn is_internal_plugin_context_message(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with("[FactCloud M15 Catalog]")
        || trimmed.starts_with("[AssetSpace M16 Catalog]")
        || trimmed.starts_with("[Background Jobs]")
        || trimmed.starts_with("[Clock:")
        || trimmed.starts_with("[Terse Worker Mode]")
        || trimmed.starts_with("[Incoming Subagent Messages]")
        || trimmed.starts_with("[Incoming Child Subagent Messages]")
        || trimmed.starts_with("[Multi-Agent Blackboard Context]")
        || trimmed.starts_with("[Interactive & Persistent Terminal Rule]")
        || trimmed.starts_with("<harness_hud ")
        || trimmed.starts_with("<room_members>")
}

fn re_harness_injected_blocks() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?is)<(?:forced_skill|forced_skill_reminder|skill_imprint|runtime_guidance|frontier_seed_probe)\b[^>]*>.*?</(?:forced_skill|forced_skill_reminder|skill_imprint|runtime_guidance|frontier_seed_probe)>",
        )
        .expect("harness injected blocks re")
    })
}

/// Strips harness-injected framing/guidance XML blocks (`<forced_skill>`,
/// `<forced_skill_reminder>`, `<skill_imprint>`, `<runtime_guidance>`, `<frontier_seed_probe>`)
/// so static harness prose and tool-inventory reminders never self-trigger domain imprints.
pub fn strip_harness_injected_blocks(text: &str) -> String {
    re_harness_injected_blocks()
        .replace_all(text, " ")
        .trim()
        .to_owned()
}

/// Extracts genuine `Role::User` text from `messages` for context-gate matching, excluding
/// `Role::System` / `Role::Assistant` / `Role::Tool` frames and stripping harness-injected blocks
/// so skill prose and runtime boilerplate never self-trigger.
pub fn extract_user_context_text(messages: &[ChatMessage]) -> String {
    let mut parts = Vec::new();
    for msg in messages {
        if msg.role != Role::User
            || msg.plugin_context_source().is_some()
            || is_internal_plugin_context_message(&msg.content)
        {
            continue;
        }
        let trimmed = strip_harness_injected_blocks(&msg.content);
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }
    parts.join("\n")
}

/// Detects compaction transitions across turns without touching `crates/core/` by tracking
/// compaction-summary system messages and active message-list shrinks.
#[derive(Debug, Default)]
pub struct CompactionObserver {
    last_message_count: usize,
    last_compaction_sig: Option<String>,
}

impl CompactionObserver {
    pub fn observe(&mut self, messages: &[ChatMessage]) -> bool {
        let mut fired = false;
        let current_sig = messages
            .iter()
            .rev()
            .find(|m| crate::m05_context_hygiene::sticky_goal::is_summary_message(m))
            .map(|m| fnv1a_hex(m.content.as_bytes()));

        if let Some(sig) = current_sig
            && self.last_compaction_sig.as_deref() != Some(sig.as_str())
        {
            self.last_compaction_sig = Some(sig);
            fired = true;
        }
        if self.last_message_count > 0 && messages.len().saturating_add(2) < self.last_message_count
        {
            fired = true;
        }
        self.last_message_count = messages.len();
        fired
    }
}

pub(crate) fn tool_name_matches(allowed: &[String], tool_name: &str) -> bool {
    allowed.is_empty() || allowed.iter().any(|t| t == tool_name)
}

pub(crate) fn tools_unlocked(
    required: &[String],
    visible_tools: Option<&BTreeSet<String>>,
) -> bool {
    if required.is_empty() {
        return true;
    }
    match visible_tools {
        Some(vis) => required.iter().all(|req| vis.contains(req)),
        None => true,
    }
}

pub(crate) fn matches_tool_call_text(
    re: &Regex,
    tool_name: &str,
    cmd_str: Option<&str>,
    serialized_args: &str,
) -> bool {
    re.is_match(tool_name)
        || cmd_str.is_some_and(|c| re.is_match(c))
        || (!serialized_args.is_empty() && re.is_match(serialized_args))
}

pub(crate) fn is_timeout_or_auto_detached(outcome: &ImprintToolOutcome<'_>) -> bool {
    let meta = outcome.output_metadata;
    if meta.get("timed_out").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let explicit_bg = meta
        .get("explicit_background")
        .and_then(Value::as_bool)
        == Some(true);
    if !explicit_bg && meta.get("auto_detached").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if outcome.output_content.contains("[AUTO-DETACHED") {
        return true;
    }
    if outcome.is_error {
        let lower = outcome.output_content.to_ascii_lowercase();
        if lower.contains("timed out") || lower.contains("timeout after") {
            return true;
        }
    }
    false
}

fn re_spill_marker() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\[Spill:\s*[^\]]*\]").expect("spill marker re"))
}

pub(crate) fn collect_spill_tags(outcome: &ImprintToolOutcome<'_>) -> BTreeSet<String> {
    let mut tags = BTreeSet::new();
    let meta = outcome.output_metadata;
    let content = outcome.output_content;

    let has_spill_meta = outcome.offloaded_path.is_some()
        || meta.contains_key("m13_spill_path")
        || meta.contains_key("m13_spill_abs_path");
    if has_spill_meta {
        tags.insert("spilled".to_owned());
    }
    if meta.get("truncated").and_then(Value::as_bool) == Some(true)
        || content.contains("[output truncated")
        || content.contains("lines omitted]")
        || content.contains("chars omitted from minified/long line")
    {
        tags.insert("truncated".to_owned());
    }
    if let Some(arr) = meta.get("spill_tags").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                tags.insert(s.to_ascii_lowercase());
            }
        }
    }
    if let Some(hint) = meta.get("m13_physical_hint").and_then(Value::as_str) {
        add_hint_tokens(&mut tags, hint);
    }

    for m in re_spill_marker().find_iter(content) {
        tags.insert("spilled".to_owned());
        let raw = m.as_str().trim_start_matches('[').trim_end_matches(']');
        if let Some((_, hint)) = raw.rsplit_once('|') {
            add_hint_tokens(&mut tags, hint);
        }
    }

    if has_spill_meta
        && let (Some(raw_b), Some(comp_b)) = (
            meta.get("m13_raw_bytes").and_then(Value::as_u64),
            meta.get("m13_compressed_bytes").and_then(Value::as_u64),
        )
        && comp_b < raw_b
    {
        tags.insert("truncated".to_owned());
    }

    tags
}

fn add_hint_tokens(tags: &mut BTreeSet<String>, hint: &str) {
    let lower = hint.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return;
    }
    if lower.contains("binary") {
        tags.insert("binary".to_owned());
    }
    if lower.contains("minified") || lower.contains("long-line") {
        tags.insert("minified".to_owned());
    }
    if lower.contains("offloaded") || lower.contains("l1") {
        tags.insert("offloaded".to_owned());
    }
    for part in lower.split([',', '/', ';', ' ']) {
        let tok = part.trim();
        if !tok.is_empty() {
            tags.insert(tok.to_owned());
        }
    }
}

pub(crate) fn scan_output_head_tail(
    content: &str,
    head_bytes: usize,
    tail_bytes: usize,
    mut f: impl FnMut(&str),
) {
    if content.is_empty() {
        return;
    }
    let total = content.len();
    if total <= head_bytes.saturating_add(tail_bytes) {
        f(content);
        return;
    }
    if head_bytes > 0 {
        let head_end = content.floor_char_boundary(head_bytes.min(total));
        if head_end > 0 {
            f(&content[..head_end]);
        }
    }
    if tail_bytes > 0 {
        let tail_start = content.ceil_char_boundary(total.saturating_sub(tail_bytes));
        if tail_start < total {
            f(&content[tail_start..]);
        }
    }
}

pub(crate) const DEFAULT_TARGET_KEY: &str = "__default__";

fn re_url_origin() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bhttps?://(?:[^/\s@]+@)?([A-Za-z0-9._-]+(?::\d{1,5})?)")
            .expect("url origin re")
    })
}

fn re_ipv4_endpoint() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?:^|[^0-9.])((?:25[0-5]|2[0-4]\d|1?\d?\d)(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3})(?::(\d{1,5}))?(?:[^0-9.]|$)",
        )
        .expect("ipv4 endpoint re")
    })
}

fn re_scope_flag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)--scope(?:=|\s+)['"]?([A-Za-z0-9._:@/-]+)['"]?"#).expect("scope flag re")
    })
}

fn is_loopback_target(key: &str) -> bool {
    let host = key.split_once(':').map_or(key, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "0.0.0.0" | "::1")
}

/// Extracts purely syntactic, domain-agnostic target identifiers from command or output text:
/// URL origins (`host[:port]`), IPv4 addresses (`ip[:port]`), and explicit `--scope <token>`.
///
/// Loopback endpoints (such as local proxy listeners `127.0.0.1:1080`) are dropped whenever at
/// least one non-loopback target is present so proxied requests stay scoped to the remote target.
/// Returns `["__default__"]` when no explicit target identifier is found.
pub(crate) fn extract_target_keys(text: &str) -> Vec<String> {
    let mut keys = BTreeSet::new();
    let mut has_explicit_port_for_host = BTreeSet::new();

    for cap in re_url_origin().captures_iter(text) {
        if let Some(m) = cap.get(1) {
            let norm = m.as_str().trim_end_matches('.').to_ascii_lowercase();
            if !norm.is_empty() {
                if let Some((host, _)) = norm.split_once(':') {
                    has_explicit_port_for_host.insert(host.to_owned());
                }
                keys.insert(norm);
            }
        }
    }

    for cap in re_ipv4_endpoint().captures_iter(text) {
        let Some(ip_match) = cap.get(1) else {
            continue;
        };
        let ip = ip_match.as_str().to_ascii_lowercase();
        if let Some(port_match) = cap.get(2) {
            has_explicit_port_for_host.insert(ip.clone());
            keys.insert(format!("{ip}:{}", port_match.as_str()));
        } else if !has_explicit_port_for_host.contains(&ip) {
            keys.insert(ip);
        }
    }

    for cap in re_scope_flag().captures_iter(text) {
        if let Some(m) = cap.get(1) {
            let norm = m.as_str().trim().to_ascii_lowercase();
            if !norm.is_empty() {
                keys.insert(format!("scope:{norm}"));
            }
        }
    }

    if keys.is_empty() {
        return vec![DEFAULT_TARGET_KEY.to_owned()];
    }

    let has_non_loopback = keys
        .iter()
        .any(|k| !k.starts_with("scope:") && !is_loopback_target(k));
    if has_non_loopback {
        keys.retain(|k| k.starts_with("scope:") || !is_loopback_target(k));
    }

    keys.into_iter().collect()
}

/// Checks whether `target` is covered by `suppressed_targets` either by exact match or by a
/// suppressed bare host matching a `host:port` endpoint.
pub(crate) fn is_target_suppressed(suppressed: &BTreeSet<String>, target: &str) -> bool {
    if suppressed.contains(target) {
        return true;
    }
    if let Some((host, _)) = target.split_once(':')
        && suppressed.contains(host)
    {
        return true;
    }
    false
}

/// Byte threshold separating terse single-line/summary outputs from rich multi-section outputs
/// when bucketing per-execution-tool zero-variance streaks.
const TERSE_EXEC_OUTPUT_MAX_BYTES: usize = 256;

/// Domain-agnostic output-structure bucket for per-execution-tool zero-variance tracking:
/// - Empty output (`0` bytes) -> `(exit_code, is_error, 0, 0)`.
/// - Terse output (`1..=256` bytes) -> unified terse bucket `(exit_code, is_error, 1, 1)` so
///   repeated short zero-gain probes with minor length differences still register as zero-variance.
/// - Rich output (`> 256` bytes) -> fine `(len_log2_bucket, line_log2_bucket)` matching
///   [`compute_output_structure_sig`] so healthy multi-section inspection does not false-trigger.
fn per_exec_output_bucket(
    exit_code: Option<i32>,
    is_error: bool,
    output_content: &str,
) -> OutputStructureSig {
    let trimmed = output_content.trim();
    if trimmed.is_empty() {
        (exit_code, is_error, 0, 0)
    } else if trimmed.len() <= TERSE_EXEC_OUTPUT_MAX_BYTES {
        (exit_code, is_error, 1, 1)
    } else {
        compute_output_structure_sig(exit_code, is_error, trimmed)
    }
}

/// Domain-agnostic per-session activity observer for standalone (non-M14) `M02` sessions
/// (`SessionDriver`, `cyber-session`, `cyber-commander` subagent workers, `code-audit`, etc.).
///
/// Feeds `loop_stall_steps` (`stall_warning`) and `zero_variance_streak` (`zero_variance_streak`)
/// into [`super::RecencyImprintCoordinator`], combining:
/// 1. Global [`StepActivityMonitor`] (`loop_stall_steps` + consecutive `homogeneous_non_delta_streak`),
/// 2. Per-tool `exit_code`-bearing output-structure streaks so alternating helper tool calls
///    (such as file writes between command runs) do not mask repeated zero-variance command runs.
#[derive(Debug)]
pub struct StandaloneActivityObserver {
    monitor: StepActivityMonitor,
    per_exec_tool_streak: BTreeMap<String, (OutputStructureSig, usize, Option<usize>)>,
}

impl Default for StandaloneActivityObserver {
    fn default() -> Self {
        Self {
            monitor: StepActivityMonitor::new(DEFAULT_ACTIVITY_WINDOW_SIZE),
            per_exec_tool_streak: BTreeMap::new(),
        }
    }
}

impl StandaloneActivityObserver {
    #[allow(clippy::too_many_arguments)]
    pub fn observe_tool(
        &mut self,
        step: usize,
        tool_name: &str,
        arguments: &Value,
        output_content: &str,
        output_metadata: &BTreeMap<String, Value>,
        is_error: bool,
        ledger_delta: bool,
    ) -> (usize, usize) {
        let raw_exit_code = output_metadata
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());

        let obs = ToolStepObservation::from_call_and_output(
            step,
            tool_name,
            arguments,
            raw_exit_code,
            is_error,
            output_content,
            ledger_delta,
        );
        self.monitor.record_tool_observation(obs);
        let snap = self.monitor.snapshot();

        let exec_tool_streak = if ledger_delta {
            self.per_exec_tool_streak.clear();
            0
        } else if raw_exit_code.is_some() {
            let bucket = per_exec_output_bucket(raw_exit_code, is_error, output_content);
            let entry = self
                .per_exec_tool_streak
                .entry(tool_name.to_owned())
                .or_insert((bucket, 0, None));
            if entry.0 == bucket {
                if entry.2 != Some(step) {
                    entry.1 = entry.1.saturating_add(1);
                    entry.2 = Some(step);
                }
            } else {
                *entry = (bucket, 1, Some(step));
            }
            entry.1
        } else {
            0
        };

        let zero_variance = snap.homogeneous_non_delta_streak.max(exec_tool_streak);
        (snap.loop_stall_steps, zero_variance)
    }
}
