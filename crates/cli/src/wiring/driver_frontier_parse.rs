//! Resilient parser for `Synthesizer` directives supporting:
//! 1. Action-Tagged flat JSONL / NDJSON ops (1 op per line, <= 2 nesting levels, fault-isolated).
//! 2. Legacy single-object JSON directives (100% backwards-compatible).
//! 3. Balanced-brace stream extraction (tolerates multi-line indentation and optional `<audit>` text).
//! 4. Deterministic lightweight JSON repair (trailing commas, stray extra `}`/`]`, unclosed brackets).
//! 5. Explicit rejection accounting (`dropped_items`) so partial or total drops are NEVER silent.

use qioqio_plugins::m11_multi_agent_orchestrator::ProbeInvariantInput;
use qioqio_plugins::m14_frontier_ledger::{
    CarrierBriefUpdateSpec, CouncilAdjudicationOp, DeferredAlternativeSpec, FrontierSinkRecord,
    MergeCellSpec, ReopenCellSpec, ReprioritizeCellSpec, SinkAliasOverlayLine, SliceHandoff,
    SupersedeEvidenceSpec, UpdateArtifactStatusSpec, UpsertTopologyEdgeSpec,
};
use serde_json::{Map, Value};

use super::driver_frontier_helpers::{
    RetireCellDirective, SynthesizerDirective, parse_invariants_value, parse_retire_cells_value,
    parse_retire_invariants_value, parse_slices_value,
};

const LEGACY_KNOWN_KEYS: &[&str] = &[
    "new_slices",
    "new_invariants",
    "reprioritize_cells",
    "retire_cells",
    "reopen_cells",
    "retire_invariants",
    "merge_cells",
    "alias_overlays",
    "supersede_evidence",
    "update_artifact_status",
    "topology_edges",
    "brief_updates",
    "deferred_alternatives",
    "council_adjudications",
    "council_eval",
    "goal_complete",
    "reset_environment",
    "final_summary",
];

/// Result of parsing a Synthesizer reply, preserving explicit drop diagnostics alongside the
/// accepted [`SynthesizerDirective`].
#[derive(Clone, Debug, Default)]
pub(crate) struct DirectiveParseReport {
    pub directive: SynthesizerDirective,
    pub accepted_ops: usize,
    pub dropped_items: Vec<String>,
    pub repaired_deterministically: bool,
}

/// Scans `raw` and extracts every top-level balanced `{...}` JSON object slice using a
/// balanced-brace state machine (respecting string quotes and escapes). Truncated/unclosed
/// trailing fragments are intentionally NOT emitted so mid-stream truncations trigger repair.
pub(crate) fn extract_balanced_json_objects(raw: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut in_string = false;
    let mut escape = false;
    let mut depth: usize = 0;
    let mut start: Option<usize> = None;

    for (i, &b) in bytes.iter().enumerate() {
        if in_string {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => {
                if depth == 0 {
                    start = Some(i);
                }
                depth += 1;
            }
            b'}' if depth > 0 => {
                depth -= 1;
                if depth == 0
                    && let Some(s) = start.take()
                {
                    out.push(&raw[s..=i]);
                }
            }
            _ => {}
        }
    }
    out
}

/// Lightweight deterministic JSON repair run only after strict `serde_json::from_str` fails.
///
/// Only repairs complete replies ending with `}` (never silently accepts mid-stream truncated
/// replies), handling real-world syntax glitches observed in long Synthesizer replies:
/// - trailing commas before `}` or `]`
/// - stray extra `}` or `]` delimiters (including `}}},{"next":...}` inside arrays)
pub(crate) fn try_deterministic_json_repair(slice: &str) -> Option<(Value, bool)> {
    if let Ok(v) = serde_json::from_str::<Value>(slice) {
        return Some((v, false));
    }
    let trimmed = slice.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let repaired = repair_brackets_and_commas(trimmed)?;
    serde_json::from_str::<Value>(&repaired)
        .ok()
        .map(|v| (v, true))
}

fn repair_brackets_and_commas(input: &str) -> Option<String> {
    // Pass 1: balance `{`/`}` and `[`/`]` outside strings, skipping stray unmatched closers
    // (including a stray `}` right before `,` or `]` inside an array).
    let chars_in: Vec<char> = input.chars().collect();
    let mut stack: Vec<char> = Vec::new();
    let mut pass1 = String::with_capacity(input.len() + 16);
    let mut in_string = false;
    let mut escape = false;

    for (idx, &ch) in chars_in.iter().enumerate() {
        if in_string {
            pass1.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                pass1.push(ch);
            }
            '{' => {
                stack.push('}');
                pass1.push(ch);
            }
            '[' => {
                stack.push(']');
                pass1.push(ch);
            }
            '}' | ']' => {
                let next_non_ws = chars_in[idx + 1..]
                    .iter()
                    .find(|c| !c.is_whitespace())
                    .copied();
                // A `}` closing the outermost object when followed by `,` or `]` (or another key)
                // is a stray duplicate `}` inside an enclosing array/object — drop it.
                if ch == '}' && stack.len() == 1 && matches!(next_non_ws, Some(',' | ']' | '"')) {
                    continue;
                }
                // A `}` inside an array where the top of stack is `]` and next token is `,` or `{`
                // is also a stray extra `}` after closing an element object — drop it.
                if ch == '}'
                    && stack.last().copied() == Some(']')
                    && matches!(next_non_ws, Some(',' | ']'))
                {
                    continue;
                }
                if stack.last().copied() == Some(ch) {
                    stack.pop();
                    pass1.push(ch);
                } else if let Some(pos) = stack.iter().rposition(|&c| c == ch) {
                    // Only close inner containers when we're not accidentally unwinding an array
                    // right before `,` or another element.
                    if matches!(next_non_ws, Some(',')) && pos == 0 {
                        continue;
                    }
                    while stack.len() > pos + 1 {
                        if let Some(missing) = stack.pop() {
                            pass1.push(missing);
                        }
                    }
                    stack.pop();
                    pass1.push(ch);
                }
                // Otherwise it is a stray extra `}` or `]` — drop it!
            }
            _ => pass1.push(ch),
        }
    }
    // Reject mid-stream truncated inputs (unterminated string or still-open containers at EOF).
    if in_string || !stack.is_empty() {
        return None;
    }

    // Pass 2: strip trailing commas immediately before `}` or `]` outside strings.
    let chars: Vec<char> = pass1.chars().collect();
    let mut out = String::with_capacity(pass1.len());
    in_string = false;
    escape = false;
    for (idx, &ch) in chars.iter().enumerate() {
        if in_string {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            continue;
        }
        if ch == ',' {
            let next_non_ws = chars[idx + 1..].iter().find(|c| !c.is_whitespace()).copied();
            if matches!(next_non_ws, Some('}' | ']')) {
                continue;
            }
        }
        out.push(ch);
    }
    Some(out)
}

/// Extracts flat handoff fields (`reuse`/`reuse_handles`, `start`/`starting_artifact`,
/// `hypothesis`/`required_scope`, `avoid`/`avoid_pitfalls`) from an op object and merges them
/// with any optional nested `handoff` object.
fn extract_merged_handoff(obj: &Map<String, Value>) -> Option<SliceHandoff> {
    let mut handoff = obj
        .get("handoff")
        .and_then(|v| match v {
            Value::Null => None,
            Value::String(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| SliceHandoff {
                    hypothesis: Some(t.to_owned()),
                    ..SliceHandoff::default()
                })
            }
            Value::Object(_) => serde_json::from_value::<SliceHandoff>(v.clone()).ok(),
            _ => None,
        })
        .unwrap_or_default();

    let push_strs = |dst: &mut Vec<String>, val: &Value| match val {
        Value::String(s) => {
            let t = s.trim();
            if !t.is_empty() && !dst.iter().any(|x| x == t) {
                dst.push(t.to_owned());
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if let Value::String(s) = item {
                    let t = s.trim();
                    if !t.is_empty() && !dst.iter().any(|x| x == t) {
                        dst.push(t.to_owned());
                    }
                }
            }
        }
        _ => {}
    };

    if let Some(v) = obj.get("reuse_handles").or_else(|| obj.get("reuse")) {
        push_strs(&mut handoff.reuse_handles, v);
    }
    if handoff.starting_artifact.is_none()
        && let Some(v) = obj.get("starting_artifact").or_else(|| obj.get("start"))
        && let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
    {
        handoff.starting_artifact = Some(s.to_owned());
    }
    if handoff.hypothesis.is_none()
        && let Some(v) = obj
            .get("hypothesis")
            .or_else(|| obj.get("required_scope"))
            .or_else(|| obj.get("experiment"))
        && let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
    {
        handoff.hypothesis = Some(s.to_owned());
    }
    if let Some(v) = obj.get("avoid_pitfalls").or_else(|| obj.get("avoid")) {
        push_strs(&mut handoff.avoid_pitfalls, v);
    }

    let clean = handoff.sanitized();
    (!clean.is_empty()).then_some(clean)
}

fn parse_single_slice_object(obj: &Map<String, Value>) -> Result<FrontierSinkRecord, String> {
    let mut normalized = obj.clone();
    if let Some(dim_str) = normalized.get("dims").and_then(Value::as_str) {
        normalized.insert(
            "dims".to_owned(),
            Value::Array(vec![Value::String(dim_str.to_owned())]),
        );
    }
    let merged_handoff = extract_merged_handoff(&normalized);
    // Remove raw `handoff` before deserializing core slice so malformed nested handoff degrades
    // gracefully without ever dropping the slice itself.
    normalized.remove("handoff");
    let mut rec = serde_json::from_value::<FrontierSinkRecord>(Value::Object(normalized))
        .map_err(|e| e.to_string())?;
    rec.handoff = merged_handoff;
    if rec.uri.trim().is_empty() {
        return Err("empty slice uri".to_owned());
    }
    Ok(rec)
}

fn parse_reprio_object(obj: &Map<String, Value>) -> Result<ReprioritizeCellSpec, String> {
    let mut normalized = obj.clone();
    let merged_handoff = extract_merged_handoff(&normalized);
    normalized.remove("handoff");
    let mut spec = serde_json::from_value::<ReprioritizeCellSpec>(Value::Object(normalized))
        .map_err(|e| e.to_string())?;
    spec.handoff = merged_handoff;
    Ok(spec)
}

fn parse_reopen_object(obj: &Map<String, Value>) -> Result<ReopenCellSpec, String> {
    let mut normalized = obj.clone();
    let merged_handoff = extract_merged_handoff(&normalized);
    normalized.remove("handoff");
    let mut spec = serde_json::from_value::<ReopenCellSpec>(Value::Object(normalized))
        .map_err(|e| e.to_string())?;
    spec.handoff = merged_handoff;
    Ok(spec)
}

fn apply_action_op(
    op_name: &str,
    obj: &Map<String, Value>,
    idx: usize,
    dir: &mut SynthesizerDirective,
    accepted_ops: &mut usize,
    dropped: &mut Vec<String>,
) {
    let op_norm = op_name.trim().to_ascii_lowercase();
    let val = Value::Object(obj.clone());
    match op_norm.as_str() {
        "slice" | "new_slice" | "new_slices" => match parse_single_slice_object(obj) {
            Ok(rec) => {
                dir.new_slices.push(rec);
                *accepted_ops += 1;
            }
            Err(e) => dropped.push(format!("op[{idx}](slice): {e}")),
        },
        "invariant" | "new_invariant" | "new_invariants" => {
            match serde_json::from_value::<ProbeInvariantInput>(val) {
                Ok(inv) if !inv.key.trim().is_empty() && !inv.rule.trim().is_empty() => {
                    dir.new_invariants.push(inv);
                    *accepted_ops += 1;
                }
                Ok(_) => dropped.push(format!("op[{idx}](invariant): empty key or rule")),
                Err(e) => dropped.push(format!("op[{idx}](invariant): {e}")),
            }
        }
        "reprio" | "reprioritize" | "reprioritize_cell" | "reprioritize_cells" => {
            match parse_reprio_object(obj) {
                Ok(spec) => {
                    dir.reprioritize_cells.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("op[{idx}](reprio): {e}")),
            }
        }
        "retire_cell" | "retire_cells" => {
            let parsed = parse_retire_cells_value(&Value::Array(vec![val]));
            if parsed.is_empty() {
                dropped.push(format!("op[{idx}](retire_cell): missing surface"));
            } else {
                dir.retire_cells.extend(parsed);
                *accepted_ops += 1;
            }
        }
        "retire_inv" | "retire_invariant" | "retire_invariants" => {
            let mut added = 0usize;
            if let Some(k) = obj.get("key").or_else(|| obj.get("id")).and_then(Value::as_str)
                && !k.trim().is_empty()
            {
                dir.retire_invariants.push(k.trim().to_owned());
                added += 1;
            }
            if let Some(keys) = obj.get("keys") {
                for k in parse_retire_invariants_value(keys) {
                    dir.retire_invariants.push(k);
                    added += 1;
                }
            }
            if added == 0 {
                dropped.push(format!("op[{idx}](retire_inv): missing key/keys"));
            } else {
                *accepted_ops += added;
            }
        }
        "reopen" | "reopen_cell" | "reopen_cells" => match parse_reopen_object(obj) {
            Ok(spec) => {
                dir.reopen_cells.push(spec);
                *accepted_ops += 1;
            }
            Err(e) => dropped.push(format!("op[{idx}](reopen): {e}")),
        },
        "merge" | "merge_cell" | "merge_cells" => match serde_json::from_value::<MergeCellSpec>(val) {
            Ok(spec) => {
                dir.merge_cells.push(spec);
                *accepted_ops += 1;
            }
            Err(e) => dropped.push(format!("op[{idx}](merge): {e}")),
        },
        "supersede" | "supersede_evidence" => {
            match serde_json::from_value::<SupersedeEvidenceSpec>(val) {
                Ok(spec) => {
                    dir.supersede_evidence.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("op[{idx}](supersede): {e}")),
            }
        }
        "artifact" | "update_artifact" | "update_artifact_status" => {
            match serde_json::from_value::<UpdateArtifactStatusSpec>(val) {
                Ok(spec) => {
                    dir.update_artifact_status.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("op[{idx}](artifact): {e}")),
            }
        }
        "alias" | "alias_overlay" | "alias_overlays" => {
            match serde_json::from_value::<SinkAliasOverlayLine>(val) {
                Ok(spec) => {
                    dir.alias_overlays.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("op[{idx}](alias): {e}")),
            }
        }
        "edge" | "topology_edge" | "topology_edges" => {
            match serde_json::from_value::<UpsertTopologyEdgeSpec>(val) {
                Ok(spec) => {
                    dir.topology_edges.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("op[{idx}](edge): {e}")),
            }
        }
        "brief" | "brief_update" | "brief_updates" => {
            match serde_json::from_value::<CarrierBriefUpdateSpec>(val) {
                Ok(spec) => {
                    dir.brief_updates.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("op[{idx}](brief): {e}")),
            }
        }
        "defer_alt" | "defer_alternative" | "deferred_alternative" | "defer_alternatives" => {
            match parse_deferred_alt_item(&val) {
                Ok(spec) => {
                    dir.deferred_alternatives.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("op[{idx}](defer_alt): {e}")),
            }
        }
        "council_eval" | "council_adjudication" | "adjudicate" => {
            match serde_json::from_value::<CouncilAdjudicationOp>(val) {
                Ok(spec) if !spec.seat.trim().is_empty() => {
                    dir.council_adjudications.push(spec);
                    *accepted_ops += 1;
                }
                Ok(_) => dropped.push(format!("op[{idx}](council_eval): empty seat")),
                Err(e) => dropped.push(format!("op[{idx}](council_eval): {e}")),
            }
        }
        "summary" | "commit" => {
            if let Some(gc) = obj.get("goal_complete").and_then(Value::as_bool) {
                dir.goal_complete = gc;
            }
            if let Some(re) = obj.get("reset_environment").and_then(Value::as_bool) {
                dir.reset_environment = re;
            }
            if let Some(rr) = obj.get("reset_reason").and_then(Value::as_str) {
                dir.reset_reason = Some(rr.to_owned());
            }
            if let Some(txt) = obj
                .get("final_summary")
                .or_else(|| obj.get("text"))
                .or_else(|| obj.get("summary"))
                .and_then(Value::as_str)
            {
                dir.final_summary = Some(txt.to_owned());
            }
            *accepted_ops += 1;
        }
        other => dropped.push(format!("op[{idx}]: unknown op '{other}'")),
    }
}

fn merge_legacy_object(
    map: &Map<String, Value>,
    dir: &mut SynthesizerDirective,
    accepted_ops: &mut usize,
    dropped: &mut Vec<String>,
) -> usize {
    let mut raw_slices_attempted = 0usize;
    if let Some(slices_val) = map.get("new_slices")
        && let Some(arr) = slices_val.as_array()
    {
        raw_slices_attempted = arr.len();
        for (i, item) in arr.iter().enumerate() {
            if let Some(obj) = item.as_object() {
                match parse_single_slice_object(obj) {
                    Ok(rec) => {
                        dir.new_slices.push(rec);
                        *accepted_ops += 1;
                    }
                    Err(e) => dropped.push(format!("new_slices[{i}]: {e}")),
                }
            } else {
                let fallback = parse_slices_value(&Value::Array(vec![item.clone()]));
                if fallback.is_empty() {
                    dropped.push(format!("new_slices[{i}]: expected object"));
                } else {
                    *accepted_ops += fallback.len();
                    dir.new_slices.extend(fallback);
                }
            }
        }
    }
    if let Some(v) = map.get("new_invariants") {
        let invs = parse_invariants_value(v);
        *accepted_ops += invs.len();
        dir.new_invariants.extend(invs);
    }
    if let Some(v) = map.get("retire_cells") {
        let items: Vec<RetireCellDirective> = parse_retire_cells_value(v);
        *accepted_ops += items.len();
        dir.retire_cells.extend(items);
    }
    if let Some(arr) = map.get("reopen_cells").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            let res = item
                .as_object()
                .ok_or_else(|| "expected object".to_owned())
                .and_then(parse_reopen_object);
            match res {
                Ok(spec) => {
                    dir.reopen_cells.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("reopen_cells[{i}]: {e}")),
            }
        }
    }
    if let Some(v) = map.get("retire_invariants") {
        let items = parse_retire_invariants_value(v);
        *accepted_ops += items.len();
        dir.retire_invariants.extend(items);
    }
    if let Some(arr) = map.get("merge_cells").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            match serde_json::from_value::<MergeCellSpec>(item.clone()) {
                Ok(spec) => {
                    dir.merge_cells.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("merge_cells[{i}]: {e}")),
            }
        }
    }
    if let Some(arr) = map.get("reprioritize_cells").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            let res = item
                .as_object()
                .ok_or_else(|| "expected object".to_owned())
                .and_then(parse_reprio_object);
            match res {
                Ok(spec) => {
                    dir.reprioritize_cells.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("reprioritize_cells[{i}]: {e}")),
            }
        }
    }
    if let Some(arr) = map.get("alias_overlays").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            match serde_json::from_value::<SinkAliasOverlayLine>(item.clone()) {
                Ok(spec) => {
                    dir.alias_overlays.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("alias_overlays[{i}]: {e}")),
            }
        }
    }
    if let Some(arr) = map.get("supersede_evidence").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            match serde_json::from_value::<SupersedeEvidenceSpec>(item.clone()) {
                Ok(spec) => {
                    dir.supersede_evidence.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("supersede_evidence[{i}]: {e}")),
            }
        }
    }
    if let Some(arr) = map.get("update_artifact_status").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            match serde_json::from_value::<UpdateArtifactStatusSpec>(item.clone()) {
                Ok(spec) => {
                    dir.update_artifact_status.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("update_artifact_status[{i}]: {e}")),
            }
        }
    }
    if let Some(arr) = map.get("topology_edges").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            match serde_json::from_value::<UpsertTopologyEdgeSpec>(item.clone()) {
                Ok(spec) => {
                    dir.topology_edges.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("topology_edges[{i}]: {e}")),
            }
        }
    }
    if let Some(arr) = map.get("brief_updates").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            match serde_json::from_value::<CarrierBriefUpdateSpec>(item.clone()) {
                Ok(spec) => {
                    dir.brief_updates.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("brief_updates[{i}]: {e}")),
            }
        }
    }
    if let Some(arr) = map
        .get("council_adjudications")
        .or_else(|| map.get("council_eval"))
        .and_then(Value::as_array)
    {
        for (i, item) in arr.iter().enumerate() {
            match serde_json::from_value::<CouncilAdjudicationOp>(item.clone()) {
                Ok(spec) if !spec.seat.trim().is_empty() => {
                    dir.council_adjudications.push(spec);
                    *accepted_ops += 1;
                }
                Ok(_) => dropped.push(format!("council_adjudications[{i}]: empty seat")),
                Err(e) => dropped.push(format!("council_adjudications[{i}]: {e}")),
            }
        }
    }
    if let Some(gc) = map.get("goal_complete").and_then(Value::as_bool) {
        dir.goal_complete = gc;
        *accepted_ops += 1;
    }
    if let Some(re) = map.get("reset_environment").and_then(Value::as_bool) {
        dir.reset_environment = re;
        *accepted_ops += 1;
    }
    if let Some(rr) = map.get("reset_reason").and_then(Value::as_str) {
        dir.reset_reason = Some(rr.to_owned());
    }
    if let Some(fs) = map.get("final_summary").and_then(Value::as_str) {
        dir.final_summary = Some(fs.to_owned());
        *accepted_ops += 1;
    }
    if let Some(arr) = map.get("deferred_alternatives").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            match parse_deferred_alt_item(item) {
                Ok(spec) => {
                    dir.deferred_alternatives.push(spec);
                    *accepted_ops += 1;
                }
                Err(e) => dropped.push(format!("deferred_alternatives[{i}]: {e}")),
            }
        }
    }
    raw_slices_attempted
}

fn parse_deferred_alt_item(val: &Value) -> Result<DeferredAlternativeSpec, String> {
    if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(DeferredAlternativeSpec {
            label: s.to_owned(),
            reason: String::new(),
            batch_tag: None,
            evidence_id: None,
        });
    }
    let spec = serde_json::from_value::<DeferredAlternativeSpec>(val.clone())
        .map_err(|e| e.to_string())?;
    if spec.label.trim().is_empty() {
        return Err("empty label / surface_or_hypothesis".to_owned());
    }
    Ok(spec)
}

/// Parses either Action-Tagged JSONL ops or a legacy single-object JSON directive with
/// deterministic bracket repair and explicit rejection accounting.
pub(crate) fn parse_synthesizer_directive_with_report(
    raw: &str,
) -> Result<DirectiveParseReport, String> {
    // Fast path: if the trimmed payload (or outermost `{...}` span) is a single legacy directive
    // object (no `"op"` JSONL ops) that had a stray extra `}` inside an array, repair it intact
    // BEFORE balanced-brace splitting would chop the object in half.
    let trimmed = raw.trim();
    if let (Some(s), Some(e)) = (trimmed.find('{'), trimmed.rfind('}'))
        && s < e
    {
        let whole = &trimmed[s..=e];
        let looks_like_action_stream = whole.contains("\"op\":") || whole.contains("\"op\" :");
        if !looks_like_action_stream
            && let Some((Value::Object(map), was_repaired)) = try_deterministic_json_repair(whole)
            && LEGACY_KNOWN_KEYS.iter().any(|k| map.contains_key(*k))
        {
            let mut report = DirectiveParseReport {
                repaired_deterministically: was_repaired,
                ..DirectiveParseReport::default()
            };
            let raw_slices_attempted = merge_legacy_object(
                &map,
                &mut report.directive,
                &mut report.accepted_ops,
                &mut report.dropped_items,
            );
            if report.accepted_ops == 0 && !report.dropped_items.is_empty() {
                return Err(format!(
                    "all directive items dropped ({})",
                    report.dropped_items.join("; ")
                ));
            }
            if raw_slices_attempted > 0 && report.directive.new_slices.is_empty() {
                return Err(format!(
                    "all {raw_slices_attempted} new_slices dropped ({})",
                    report.dropped_items.join("; ")
                ));
            }
            return Ok(report);
        }
    }

    let chunks = extract_balanced_json_objects(raw);
    if chunks.is_empty() {
        return Err("no JSON object found in reply".to_owned());
    }

    let mut report = DirectiveParseReport::default();
    let mut recognized_objects = 0usize;
    let mut raw_slices_attempted = 0usize;
    let mut parse_errors: Vec<String> = Vec::new();

    for (idx, chunk) in chunks.iter().enumerate() {
        let Some((val, was_repaired)) = try_deterministic_json_repair(chunk) else {
            let err = serde_json::from_str::<Value>(chunk)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "invalid JSON object".to_owned());
            parse_errors.push(format!("chunk[{idx}]: {err}"));
            continue;
        };
        if was_repaired {
            report.repaired_deterministically = true;
        }
        let Some(map) = val.as_object() else {
            continue;
        };
        if let Some(op_name) = map.get("op").or_else(|| map.get("action")).and_then(Value::as_str) {
            recognized_objects += 1;
            apply_action_op(
                op_name,
                map,
                idx,
                &mut report.directive,
                &mut report.accepted_ops,
                &mut report.dropped_items,
            );
        } else if LEGACY_KNOWN_KEYS.iter().any(|k| map.contains_key(*k)) {
            recognized_objects += 1;
            raw_slices_attempted += merge_legacy_object(
                map,
                &mut report.directive,
                &mut report.accepted_ops,
                &mut report.dropped_items,
            );
        }
    }

    if recognized_objects == 0 {
        if !parse_errors.is_empty() {
            return Err(format!("invalid JSON syntax: {}", parse_errors.join("; ")));
        }
        return Err("JSON object contains none of the SynthesizerDirective keys or ops".to_owned());
    }

    report.dropped_items.extend(parse_errors);

    // Zero-silent-drop gate: reject replies where items were attempted but zero succeeded
    // (or all proposed `new_slices` failed deserialization) so the caller triggers targeted repair.
    if report.accepted_ops == 0 && !report.dropped_items.is_empty() {
        return Err(format!(
            "all directive items dropped ({})",
            report.dropped_items.join("; ")
        ));
    }
    if raw_slices_attempted > 0 && report.directive.new_slices.is_empty() {
        return Err(format!(
            "all {raw_slices_attempted} new_slices dropped ({})",
            report.dropped_items.join("; ")
        ));
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_action_tagged_flat_jsonl_with_audit_block_and_fault_isolation() {
        let raw = r#"<audit>
1. Shared unproven premise: single-stage ring arithmetic only.
</audit>
{"op":"slice","uri":"artifact::blob31","dims":"computation_and_transform","trust":"inferred","tier":"critical","ev":"ev-12","reuse":"art-2","start":"art-2","hypothesis":"Test 2-step non-commutative bit-rotation + arithmetic composite","avoid":"single-stage linear XOR"}
{"op":"slice","uri":"","dims":["computation_and_transform"]}
{"op":"reprio","surface":"artifact::vm_loop","dim":"computation_and_transform","tier":"deferred","reason":"fully reversed; sink disconnected"}
{"op":"summary","goal_complete":false,"text":"Pivoted to composite synthesis"}"#;

        let report = parse_synthesizer_directive_with_report(raw).expect("valid JSONL ops");
        assert_eq!(report.directive.new_slices.len(), 1);
        let h = report.directive.new_slices[0]
            .handoff
            .as_ref()
            .expect("flat handoff lifted");
        assert_eq!(h.reuse_handles, vec!["art-2"]);
        assert_eq!(h.starting_artifact.as_deref(), Some("art-2"));
        assert_eq!(
            h.hypothesis.as_deref(),
            Some("Test 2-step non-commutative bit-rotation + arithmetic composite")
        );
        assert_eq!(h.avoid_pitfalls, vec!["single-stage linear XOR"]);
        assert_eq!(report.directive.reprioritize_cells.len(), 1);
        assert_eq!(
            report.directive.final_summary.as_deref(),
            Some("Pivoted to composite synthesis")
        );
        assert_eq!(report.dropped_items.len(), 1);
        assert!(report.dropped_items[0].contains("empty slice uri"));
    }

    #[test]
    fn rescues_real_world_string_avoid_pitfalls_and_extra_closing_braces() {
        // Exact R3/R5 failure pattern: `avoid_pitfalls` emitted as a single scalar string.
        let scalar_ap = r#"{"new_slices":[{"uri":"validator::blob31","dims":["computation_and_transform"],"trust":"inferred","priority_tier":"critical","linked_evidence_ids":["ev-1"],"handoff":{"reuse_handles":["art-1"],"starting_artifact":"bin-1","avoid_pitfalls":"Do not repeat single-layer XOR; test depth-2 composite"}}],"final_summary":"ok"}"#;
        let r1 = parse_synthesizer_directive_with_report(scalar_ap).expect("scalar avoid_pitfalls");
        assert_eq!(r1.directive.new_slices.len(), 1);
        let h = r1.directive.new_slices[0].handoff.as_ref().unwrap();
        assert_eq!(
            h.avoid_pitfalls,
            vec!["Do not repeat single-layer XOR; test depth-2 composite"]
        );

        // Exact R1/R2 failure pattern: stray extra `}` inside nested array.
        let stray_brace = r#"{"reprioritize_cells":[{"surface":"validator@0x1390","dimension":"computation_and_transform","priority_tier":"high","reason":"check","handoff":{"avoid_pitfalls":["skip"]}}},{"surface":"validator@0x1400","priority_tier":"low","reason":"done"}],"final_summary":"repaired"}"#;
        let r2 = parse_synthesizer_directive_with_report(stray_brace)
            .expect("deterministic brace repair rescues stray }");
        assert!(r2.repaired_deterministically);
        assert_eq!(r2.directive.reprioritize_cells.len(), 2);
        assert_eq!(r2.directive.final_summary.as_deref(), Some("repaired"));
    }

    #[test]
    fn rejects_when_all_proposed_new_slices_fail_instead_of_silent_zero() {
        let bad = r#"{"new_slices":[{"uri":"","dims":["dataflow_and_input"]}],"final_summary":"attempted 1 slice"}"#;
        let err = parse_synthesizer_directive_with_report(bad)
            .expect_err("all-dropped new_slices must fail so repair retry fires");
        assert!(err.contains("all 1 new_slices dropped"));
    }

    #[test]
    fn parses_origin_consultant_and_council_eval_jsonl_and_tolerates_malformed_tags() {
        use qioqio_plugins::m14_frontier_ledger::CouncilVerdict;

        let raw = r#"{"op":"slice","uri":"artifact::blob31","dims":["computation_and_transform"],"trust":"inferred","tier":"critical","origin_consultant":"council-2","hypothesis":"Test composite depth-3 ARX"}
{"op":"slice","uri":"artifact::other","dims":["dataflow_and_input"],"origin_consultant":{"bad":true}}
{"op":"reopen","surface":"artifact::blob31","dim":"computation_and_transform","required_new_scope":"depth3_const","origin_consultant":["council-1"]}
{"op":"reprio","surface":"artifact::other","tier":"high","reason":"promote","origin_consultant":"council-2"}
{"op":"council_eval","seat":"council-1","verdict":"rejected_contradicts_evidence","reason":"conflicts with ev-2"}
{"op":"council_eval","seat":"council-2","verdict":"adopted","reason":"novel synthesis path"}
{"op":"council_eval","seat":"council-3","verdict":"weird_unknown_tag"}
{"op":"summary","text":"done"}"#;

        let report = parse_synthesizer_directive_with_report(raw).expect("lenient council ops");
        assert_eq!(report.directive.new_slices.len(), 2);
        assert_eq!(
            report.directive.new_slices[0].origin_consultant.as_deref(),
            Some("council-2")
        );
        // Non-string malformed origin_consultant degrades to None without dropping the slice.
        assert_eq!(report.directive.new_slices[1].origin_consultant, None);
        assert_eq!(
            report.directive.reopen_cells[0].origin_consultant.as_deref(),
            Some("council-1")
        );
        assert_eq!(
            report.directive.reprioritize_cells[0]
                .origin_consultant
                .as_deref(),
            Some("council-2")
        );
        assert_eq!(report.directive.council_adjudications.len(), 3);
        assert_eq!(
            report.directive.council_adjudications[0].verdict,
            CouncilVerdict::RejectedContradictsEvidence
        );
        assert_eq!(
            report.directive.council_adjudications[1].verdict,
            CouncilVerdict::Adopted
        );
        assert_eq!(
            report.directive.council_adjudications[2].verdict,
            CouncilVerdict::Noted
        );
        assert!(report.dropped_items.is_empty());
    }
}
