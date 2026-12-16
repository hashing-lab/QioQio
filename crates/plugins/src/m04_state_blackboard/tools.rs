use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, IntentClaim, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::{Map, Value, json};

use super::slots::{
    BlackboardSlotKind, SlotWriteRequest, archive_superseded_entry, write_slot_entry,
};
use super::store_sqlite::{str_to_kind, str_to_layer};
use super::types::{LEDGER_QUERY_TOP_K, clamp_intent_lease_secs};

fn parse_layer_opt(val: Option<&str>) -> CoreResult<Option<BlackboardLayer>> {
    match val {
        None => Ok(None),
        Some(s) => str_to_layer(s).map(Some),
    }
}

fn parse_kind_opt(val: Option<&str>) -> CoreResult<Option<BlackboardEntryKind>> {
    match val {
        None => Ok(None),
        Some(s) => str_to_kind(s).map(Some),
    }
}

pub(crate) fn parse_from_facts(args: &Value) -> Vec<String> {
    args.get("from_facts")
        .or_else(|| args.get("value").and_then(|v| v.get("from_facts")))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) async fn exec_bb_read(store: &dyn BlackboardStore, args: &Value) -> CoreResult<ToolOutput> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_read", "missing required string 'key'"))?;
    match store.read(key).await? {
        Some(entry) => Ok(ToolOutput::ok(serde_json::to_string_pretty(&entry)?)
            .with_metadata("found", json!(true))
            .with_metadata("version", json!(entry.version))),
        None => Ok(ToolOutput::ok(json!({"found": false, "key": key}).to_string())
            .with_metadata("found", json!(false))),
    }
}

/// Losslessly merges optional convenience `summary` and `doc` tool parameters into `value`.
/// Stored payloads are never sanitized or stripped of newlines/backticks.
fn merge_summary_doc_args(args: &Value, value: Value) -> Value {
    let summary_arg = args
        .get("summary")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let doc_arg = args.get("doc").filter(|v| !v.is_null());
    if summary_arg.is_none() && doc_arg.is_none() {
        return value;
    }
    match value {
        Value::Null => {
            let mut map = Map::new();
            if let Some(summary) = summary_arg {
                map.insert("summary".to_owned(), Value::String(summary.to_owned()));
            }
            if let Some(doc) = doc_arg {
                map.insert("doc".to_owned(), doc.clone());
            }
            Value::Object(map)
        }
        Value::Object(mut map) => {
            if let Some(summary) = summary_arg
                && !map.contains_key("summary")
            {
                map.insert("summary".to_owned(), Value::String(summary.to_owned()));
            }
            if let Some(doc) = doc_arg
                && !map.contains_key("doc")
            {
                map.insert("doc".to_owned(), doc.clone());
            }
            Value::Object(map)
        }
        other => {
            let mut map = Map::new();
            if let Some(summary) = summary_arg {
                map.insert("summary".to_owned(), Value::String(summary.to_owned()));
            }
            if let Some(doc) = doc_arg {
                map.insert("doc".to_owned(), doc.clone());
                map.insert("value".to_owned(), other);
            } else {
                map.insert("doc".to_owned(), other);
            }
            Value::Object(map)
        }
    }
}

pub(crate) async fn exec_bb_write(
    store: &dyn BlackboardStore,
    args: &Value,
    author: &AgentId,
) -> CoreResult<(ToolOutput, Option<(String, BlackboardLayer)>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_write", "missing required string 'key'"))?;
    let supersede_key = args
        .get("supersede_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(slot_raw) = args.get("slot").and_then(Value::as_str) {
        let slot = BlackboardSlotKind::parse(slot_raw)?;
        let value = merge_summary_doc_args(args, args.get("value").cloned().unwrap_or(Value::Null));
        let critical = args
            .get("critical")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let outcome = write_slot_entry(
            store,
            SlotWriteRequest {
                slot,
                key: key.to_owned(),
                value,
                supersede_key,
                critical,
                author: author.clone(),
            },
        )
        .await?;
        let layer = slot.default_layer();
        let storage_key = outcome.record.storage_key.clone();
        let mut out = ToolOutput::ok(
            json!({
                "slot": slot.as_str(),
                "key": outcome.record.key,
                "storage_key": storage_key,
                "layer": layer,
                "version": outcome.version,
                "archived_superseded_key": outcome.archived_superseded_key,
            })
            .to_string(),
        )
        .with_metadata("version", json!(outcome.version));
        if let Some(archived) = outcome.archived_superseded_key {
            out = out.with_metadata("archived_superseded_key", json!(archived));
        }
        return Ok((out, Some((storage_key, layer))));
    }

    let layer = args
        .get("layer")
        .and_then(Value::as_str)
        .map(str_to_layer)
        .transpose()?
        .unwrap_or(BlackboardLayer::Working);
    let kind = args
        .get("kind")
        .and_then(Value::as_str)
        .map(str_to_kind)
        .transpose()?
        .unwrap_or(BlackboardEntryKind::Finding);
    let mut value = merge_summary_doc_args(args, args.get("value").cloned().unwrap_or(Value::Null));
    let from_facts = parse_from_facts(args);
    let target = args.get("target").and_then(Value::as_str);

    if let Value::Object(ref mut map) = value {
        if !from_facts.is_empty() && !map.contains_key("from_facts") {
            map.insert("from_facts".to_owned(), json!(from_facts));
        }
        if let Some(t) = target
            && !map.contains_key("target")
        {
            map.insert("target".to_owned(), json!(t));
        }
    }

    let archived_superseded = if let Some(old_key) = supersede_key.as_deref() {
        archive_superseded_entry(store, old_key, None, key, author).await?
    } else {
        None
    };

    let entry = BlackboardEntry::new(key, layer, kind, value, author.clone());
    let version = store.write(entry).await?;
    let mut out = ToolOutput::ok(
        json!({
            "key": key,
            "layer": layer,
            "kind": kind,
            "version": version,
            "archived_superseded_key": archived_superseded,
        })
        .to_string(),
    )
    .with_metadata("version", json!(version));
    if let Some(archived) = archived_superseded {
        out = out.with_metadata("archived_superseded_key", json!(archived));
    }
    Ok((out, Some((key.to_owned(), layer))))
}

pub(crate) async fn exec_bb_delete(
    store: &dyn BlackboardStore,
    args: &Value,
    author: &AgentId,
) -> CoreResult<(ToolOutput, Option<String>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_delete", "missing required string 'key'"))?;
    let deleted = store.delete(key, author).await?;
    let out = ToolOutput::ok(json!({"key": key, "deleted": deleted}).to_string())
        .with_metadata("deleted", json!(deleted));
    Ok((out, deleted.then(|| key.to_owned())))
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x309F // Hiragana
            | 0x30A0..=0x30FF // Katakana
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0x1100..=0x11FF // Hangul Jamo
            | 0xAC00..=0xD7AF // Hangul Syllables
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RecallTokenKind {
    Word,
    CjkBigram,
    CjkChar,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RecallToken {
    text: String,
    kind: RecallTokenKind,
}

fn push_unique_token(out: &mut Vec<RecallToken>, seen: &mut HashSet<String>, text: String, kind: RecallTokenKind) {
    if !text.is_empty() && seen.insert(text.clone()) {
        out.push(RecallToken { text, kind });
    }
}

fn push_word_with_camel_splits(raw_word: &str, out: &mut Vec<RecallToken>, seen: &mut HashSet<String>) {
    let lower_full = raw_word.to_lowercase();
    push_unique_token(out, seen, lower_full, RecallTokenKind::Word);

    // Split camelCase / PascalCase ASCII boundaries (e.g. "refreshToken" -> "refresh", "token").
    let chars: Vec<char> = raw_word.chars().collect();
    if chars.len() < 3 {
        return;
    }
    let mut part_start = 0usize;
    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let cur = chars[i];
        let next_is_lower = chars.get(i + 1).is_some_and(|c| c.is_lowercase());
        let boundary = (prev.is_lowercase() && cur.is_uppercase())
            || (prev.is_uppercase() && cur.is_uppercase() && next_is_lower);
        if boundary && i > part_start {
            let sub: String = chars[part_start..i].iter().collect::<String>().to_lowercase();
            push_unique_token(out, seen, sub, RecallTokenKind::Word);
            part_start = i;
        }
    }
    if part_start > 0 && part_start < chars.len() {
        let sub: String = chars[part_start..].iter().collect::<String>().to_lowercase();
        push_unique_token(out, seen, sub, RecallTokenKind::Word);
    }
}

/// Tokenizes text into Unicode words (with camelCase subwords) plus CJK single characters
/// and overlapping 2-character CJK bigrams.
fn tokenize_for_recall(text: &str) -> Vec<RecallToken> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut word_buf = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_word = |buf: &mut String, out: &mut Vec<RecallToken>, seen: &mut HashSet<String>| {
        if !buf.is_empty() {
            push_word_with_camel_splits(buf, out, seen);
            buf.clear();
        }
    };
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<RecallToken>, seen: &mut HashSet<String>| {
        if run.is_empty() {
            return;
        }
        for pair in run.windows(2) {
            let mut bg = String::with_capacity(pair[0].len_utf8() + pair[1].len_utf8());
            bg.push(pair[0]);
            bg.push(pair[1]);
            push_unique_token(out, seen, bg, RecallTokenKind::CjkBigram);
        }
        for &ch in run.iter() {
            push_unique_token(out, seen, ch.to_string(), RecallTokenKind::CjkChar);
        }
        run.clear();
    };

    for ch in text.chars() {
        if is_cjk_char(ch) {
            flush_word(&mut word_buf, &mut out, &mut seen);
            cjk_run.push(ch);
        } else if ch.is_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut out, &mut seen);
            word_buf.push(ch);
        } else {
            flush_word(&mut word_buf, &mut out, &mut seen);
            flush_cjk(&mut cjk_run, &mut out, &mut seen);
        }
    }
    flush_word(&mut word_buf, &mut out, &mut seen);
    flush_cjk(&mut cjk_run, &mut out, &mut seen);
    out
}

fn char_bigrams(s: &str) -> Vec<(char, char)> {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() < 2 {
        return Vec::new();
    }
    let mut bigrams: Vec<(char, char)> = chars.windows(2).map(|w| (w[0], w[1])).collect();
    bigrams.sort_unstable();
    bigrams
}

/// Sorensen-Dice coefficient over sorted character bigrams (handles duplicates cleanly).
fn bigram_dice_similarity(a: &str, b: &str) -> f64 {
    let ba = char_bigrams(a);
    let bb = char_bigrams(b);
    if ba.is_empty() || bb.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut inter) = (0usize, 0usize, 0usize);
    while i < ba.len() && j < bb.len() {
        match ba[i].cmp(&bb[j]) {
            std::cmp::Ordering::Equal => {
                inter += 1;
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    (2.0 * inter as f64) / ((ba.len() + bb.len()) as f64)
}

/// Ordered character subsequence ratio when `needle` is a compact abbreviation of `haystack`.
fn subsequence_similarity(needle: &str, haystack: &str) -> f64 {
    let n_chars: Vec<char> = needle.chars().collect();
    let h_chars: Vec<char> = haystack.chars().collect();
    if n_chars.len() < 3 || h_chars.len() < n_chars.len() || n_chars.len() * 3 < h_chars.len() {
        return 0.0;
    }
    let mut ni = 0usize;
    for &hc in &h_chars {
        if hc == n_chars[ni] {
            ni += 1;
            if ni == n_chars.len() {
                return (n_chars.len() as f64 / h_chars.len() as f64).min(1.0);
            }
        }
    }
    0.0
}

fn best_fuzzy_similarity(query_tok: &str, candidates: &[String]) -> f64 {
    if query_tok.chars().count() < 3 {
        return 0.0;
    }
    let mut best = 0.0f64;
    for cand in candidates.iter().take(128) {
        if cand.chars().count() < 3 {
            continue;
        }
        let dice = bigram_dice_similarity(query_tok, cand);
        if dice > best {
            best = dice;
        }
        let subseq = subsequence_similarity(query_tok, cand);
        if subseq > best {
            best = subseq;
        }
        if best >= 0.95 {
            break;
        }
    }
    if best >= 0.45 { best } else { 0.0 }
}

fn score_entry_for_query(entry: &BlackboardEntry, q_lower: &str, q_tokens: &[RecallToken]) -> f64 {
    let key_lower = entry.key.to_lowercase();
    let summary_lower = entry
        .value
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_default();
    let body_lower = match &entry.value {
        Value::String(s) => s.to_lowercase(),
        Value::Object(map) if !summary_lower.is_empty() => {
            let mut rest = Map::new();
            for (k, v) in map {
                if k != "summary" {
                    rest.insert(k.clone(), v.clone());
                }
            }
            if rest.is_empty() {
                String::new()
            } else {
                serde_json::to_string(&Value::Object(rest))
                    .unwrap_or_default()
                    .to_lowercase()
            }
        }
        other => serde_json::to_string(other)
            .unwrap_or_default()
            .to_lowercase(),
    };

    let mut score = 0.0f64;

    // Exact / phrase boosts across key -> summary -> body.
    if key_lower == q_lower {
        score += 120.0;
    } else if key_lower.contains(q_lower) {
        score += 45.0;
    }
    if !summary_lower.is_empty() && summary_lower.contains(q_lower) {
        score += 35.0;
    }
    if body_lower.contains(q_lower) {
        score += 15.0;
    }

    let key_toks: Vec<String> = tokenize_for_recall(&entry.key)
        .into_iter()
        .map(|t| t.text)
        .collect();
    let summary_toks: Vec<String> = if summary_lower.is_empty() {
        Vec::new()
    } else {
        tokenize_for_recall(&summary_lower)
            .into_iter()
            .map(|t| t.text)
            .collect()
    };
    let body_toks: Vec<String> = tokenize_for_recall(&body_lower)
        .into_iter()
        .map(|t| t.text)
        .collect();

    let key_set: HashSet<&str> = key_toks.iter().map(String::as_str).collect();
    let summary_set: HashSet<&str> = summary_toks.iter().map(String::as_str).collect();
    let body_set: HashSet<&str> = body_toks.iter().map(String::as_str).collect();

    let mut matched_tokens = 0usize;
    for qt in q_tokens {
        let w = match qt.kind {
            RecallTokenKind::CjkBigram => 2.2,
            RecallTokenKind::Word if qt.text.chars().count() >= 2 => 1.5,
            RecallTokenKind::CjkChar => 0.8,
            RecallTokenKind::Word => 0.5,
        };
        let mut tok_score = 0.0f64;
        let multi_char = qt.text.chars().count() >= 2;

        if key_set.contains(qt.text.as_str()) {
            tok_score += 12.0 * w;
        } else if multi_char && key_lower.contains(&qt.text) {
            tok_score += 6.0 * w;
        }

        if !summary_lower.is_empty() {
            if summary_set.contains(qt.text.as_str()) {
                tok_score += 8.0 * w;
            } else if multi_char && summary_lower.contains(&qt.text) {
                tok_score += 4.0 * w;
            }
        }

        if body_set.contains(qt.text.as_str()) {
            tok_score += 3.5 * w;
        } else if multi_char && body_lower.contains(&qt.text) {
            tok_score += 1.5 * w;
        }

        // Lightweight fuzzy fallback for missed multi-char word tokens.
        if tok_score == 0.0 && qt.kind == RecallTokenKind::Word {
            let key_fuzzy = best_fuzzy_similarity(&qt.text, &key_toks);
            let sum_fuzzy = best_fuzzy_similarity(&qt.text, &summary_toks);
            let body_fuzzy = best_fuzzy_similarity(&qt.text, &body_toks);
            let fuzzy = (key_fuzzy * 7.0).max(sum_fuzzy * 5.0).max(body_fuzzy * 2.5);
            tok_score += fuzzy;
        }

        if tok_score > 0.0 {
            matched_tokens += 1;
            score += tok_score;
        }
    }

    if q_tokens.len() >= 2 && matched_tokens > 0 {
        let coverage = matched_tokens as f64 / q_tokens.len() as f64;
        score += 10.0 * coverage;
    }

    score
}

/// Ranks blackboard entries against a natural-language or keyword `query`, returning at most
/// `top_k` matches sorted by descending relevance (with deterministic tie-breaking).
pub fn rank_entries_for_query(
    entries: Vec<BlackboardEntry>,
    query: &str,
    top_k: usize,
) -> Vec<BlackboardEntry> {
    let trimmed = query.trim();
    if trimmed.is_empty() || top_k == 0 {
        return entries.into_iter().take(top_k).collect();
    }
    let q_lower = trimmed.to_lowercase();
    let q_tokens = tokenize_for_recall(trimmed);

    let mut scored: Vec<(f64, BlackboardEntry)> = entries
        .into_iter()
        .filter_map(|entry| {
            let s = score_entry_for_query(&entry, &q_lower, &q_tokens);
            (s > 0.0).then_some((s, entry))
        })
        .collect();

    scored.sort_by(|(sa, a), (sb, b)| {
        sb.total_cmp(sa)
            .then_with(|| a.layer.cmp(&b.layer))
            .then_with(|| Reverse(a.updated_at).cmp(&Reverse(b.updated_at)))
            .then_with(|| a.key.cmp(&b.key))
    });
    scored.truncate(top_k);
    scored.into_iter().map(|(_, entry)| entry).collect()
}

pub(crate) async fn exec_bb_list(store: &dyn BlackboardStore, args: &Value) -> CoreResult<ToolOutput> {
    let layer = parse_layer_opt(args.get("layer").and_then(Value::as_str))?;
    let kind = parse_kind_opt(args.get("kind").and_then(Value::as_str))?;
    let prefix = args
        .get("prefix")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let top_k = args
        .get("top_k")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(32)
        .clamp(1, 256);

    let fetch_limit = if query.is_some() {
        top_k.max(LEDGER_QUERY_TOP_K)
    } else {
        top_k
    };
    let fetched = store
        .list(BlackboardQuery {
            layer,
            kind,
            prefix,
            top_k: fetch_limit,
        })
        .await?;
    let entries = match query.as_deref() {
        Some(q) => rank_entries_for_query(fetched, q, top_k),
        None => fetched,
    };
    let intents = if args
        .get("include_intents")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        store.list_intents().await?
    } else {
        Vec::new()
    };

    let payload = json!({
        "count": entries.len(),
        "entries": entries,
        "intents": intents,
    });
    Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?))
}

pub(crate) async fn exec_bb_claim(
    store: &dyn BlackboardStore,
    args: &Value,
    agent_id: &AgentId,
    default_lease_secs: u64,
) -> CoreResult<(ToolOutput, Option<String>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_claim", "missing required string 'key'"))?;
    let lease_secs = clamp_intent_lease_secs(
        args.get("lease_secs")
            .and_then(Value::as_u64)
            .unwrap_or(default_lease_secs),
    );
    let from_facts = parse_from_facts(args);
    let note = match (
        args.get("note").and_then(Value::as_str),
        from_facts.is_empty(),
    ) {
        (Some(n), true) => Some(n.to_owned()),
        (Some(n), false) => Some(format!("{n} [from_facts: {}]", from_facts.join(", "))),
        (None, false) => Some(format!("[from_facts: {}]", from_facts.join(", "))),
        (None, true) => None,
    };

    let claimed = store
        .claim_intent(IntentClaim::new(key, agent_id.clone(), lease_secs, note))
        .await?;
    let out = ToolOutput::ok(
        json!({"key": key, "owner": agent_id.as_str(), "claimed": claimed, "lease_secs": lease_secs})
            .to_string(),
    )
    .with_metadata("claimed", json!(claimed));
    Ok((out, claimed.then(|| key.to_owned())))
}

pub(crate) async fn exec_bb_release(
    store: &dyn BlackboardStore,
    args: &Value,
    agent_id: &AgentId,
) -> CoreResult<(ToolOutput, Option<String>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_release", "missing required string 'key'"))?;
    let released = store.release_intent(key, agent_id).await?;
    let out = ToolOutput::ok(
        json!({"key": key, "owner": agent_id.as_str(), "released": released}).to_string(),
    )
    .with_metadata("released", json!(released));
    Ok((out, released.then(|| key.to_owned())))
}

pub(crate) struct BbReadTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbReadTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({"key": {"type": "string"}}));
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new("bb_read", "Read a single entry from the shared blackboard.", s)
            .with_read_only(true)
            .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        exec_bb_read(self.store.as_ref(), &args).await
    }
}

pub(crate) struct BbWriteTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbWriteTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "key": {"type": "string"},
                "slot": {
                    "type": "string",
                    "enum": ["constraints", "interface_contracts", "accepted_decisions", "open_conflicts", "artifacts"],
                    "description": "Structured semantic slot for keyed collaborative blackboard entries."
                },
                "supersede_key": {
                    "type": "string",
                    "description": "Optional prior key to archive as Superseded when writing this updated slot/entry."
                },
                "critical": {
                    "type": "boolean",
                    "description": "Mark an open_conflicts slot as critical so M07 stop gate blocks until resolved."
                },
                "layer": {"type": "string", "enum": ["core", "working", "archive"]},
                "kind": {"type": "string", "enum": ["fact", "intent", "hint", "finding"]},
                "target": {"type": "string"},
                "from_facts": {"type": "array", "items": {"type": "string"}},
                "summary": {
                    "type": "string",
                    "description": "Optional concise single-line summary projected into prompts; stored cleanly inside value JSON object."
                },
                "doc": {
                    "description": "Optional full detailed payload stored alongside summary and retrievable via bb_read."
                },
                "value": {}
            }),
        );
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new("bb_write", "Write or update a blackboard entry.", s)
            .with_read_only(false)
            .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(exec_bb_write(self.store.as_ref(), &args, &ctx.agent_id).await?.0)
    }
}

pub(crate) struct BbDeleteTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbDeleteTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({"key": {"type": "string"}}));
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new("bb_delete", "Delete an entry from the shared blackboard.", s)
            .with_read_only(false)
            .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(exec_bb_delete(self.store.as_ref(), &args, &ctx.agent_id).await?.0)
    }
}

pub(crate) struct BbListTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbListTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "layer": {"type": "string", "enum": ["core", "working", "archive"]},
                "kind": {"type": "string", "enum": ["fact", "intent", "hint", "finding"]},
                "prefix": {"type": "string"},
                "query": {
                    "type": "string",
                    "description": "Optional keyword/fuzzy recall query ranked across key, summary, and entry content."
                },
                "top_k": {"type": "integer", "minimum": 1, "maximum": 256},
                "include_intents": {"type": "boolean"}
            }),
        );
        ToolSpec::new(
            "bb_list",
            "List bounded top-k entries from the shared blackboard.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        exec_bb_list(self.store.as_ref(), &args).await
    }
}

pub(crate) struct BbClaimTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
    pub(crate) default_lease_secs: u64,
}

#[async_trait]
impl Tool for BbClaimTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "key": {"type": "string"},
                "lease_secs": {"type": "integer", "minimum": 0},
                "note": {"type": "string"},
                "from_facts": {"type": "array", "items": {"type": "string"}}
            }),
        );
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new(
            "bb_claim",
            "Atomically claim an intent lock on a shared blackboard key.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["blackboard".to_owned(), "lock".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(
            exec_bb_claim(self.store.as_ref(), &args, &ctx.agent_id, self.default_lease_secs)
                .await?
                .0,
        )
    }
}

pub(crate) struct BbReleaseTool {
    pub(crate) store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbReleaseTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({"key": {"type": "string"}}));
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new(
            "bb_release",
            "Release an owned intent lock on the shared blackboard.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["blackboard".to_owned(), "lock".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(exec_bb_release(self.store.as_ref(), &args, &ctx.agent_id).await?.0)
    }
}
