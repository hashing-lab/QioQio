//! Domain-agnostic imprint signal matching, message sanitization, and ephemeral tail rendering.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use qioqio_core::{ChatMessage, Role, ToolSpec, fnv1a_hex};
use regex::Regex;
use serde_json::Value;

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
    {
        if !last.content.is_empty() && !last.content.ends_with('\n') {
            last.content.push('\n');
        }
        last.content.push_str(&suffix);
    } else {
        messages.push(ChatMessage::user(suffix));
    }
}

fn re_harness_injected_blocks() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?is)<(?:forced_skill|forced_skill_reminder|skill_imprint)\b[^>]*>.*?</(?:forced_skill|forced_skill_reminder|skill_imprint)>",
        )
        .expect("harness injected blocks re")
    })
}

/// Extracts genuine `Role::User` text from `messages` for context-gate matching, excluding
/// `Role::System` / `Role::Assistant` / `Role::Tool` frames and stripping injected `<forced_skill>`,
/// `<forced_skill_reminder>`, and `<skill_imprint>` blocks so skill prose never self-triggers.
pub fn extract_user_context_text(messages: &[ChatMessage]) -> String {
    let mut parts = Vec::new();
    for msg in messages {
        if msg.role != Role::User {
            continue;
        }
        let cleaned = re_harness_injected_blocks().replace_all(&msg.content, " ");
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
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
