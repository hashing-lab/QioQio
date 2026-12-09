//! Generic JSON → structured conversation block extraction (`Raw JSON → Dialogue` mode).
//!
//! Handles QioQio `llm_trace.jsonl` records (`request.messages`, `request.static_system_prefix`,
//! `response.{reasoning_content, content, tool_calls}`) as well as standard OpenAI (`choices`)
//! and Anthropic (`content: [{type: "thinking"|"text"|"tool_use"|"tool_result"}]`) payloads.

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::call_trace::CallTraceDetailTab;
use super::call_trace_search::{DialogueBlock, DialogueBlockKind, looks_like_json_structure};

/// Extracts structured conversation blocks directly from any QioQio Trace JSON or standard
/// OpenAI / Anthropic conversation JSON (`request.messages` / `messages` / `response` / `choices`).
#[must_use]
pub fn extract_dialogue_blocks_from_json(
    key_prefix: &str,
    raw_json: &str,
    fallback_ts: DateTime<Utc>,
) -> Option<Vec<DialogueBlock>> {
    let val: Value = serde_json::from_str(raw_json).ok()?;
    let obj = val.as_object()?;
    let mut blocks = Vec::new();

    let ts = obj
        .get("finished_at")
        .or_else(|| obj.get("started_at"))
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or(fallback_ts);
    let dur = obj.get("duration_ms").and_then(Value::as_u64);

    // 1. System prompt (`request.static_system_prefix` or top-level `system`)
    let sys_text = obj
        .get("request")
        .and_then(|r| r.get("static_system_prefix"))
        .and_then(Value::as_str)
        .or_else(|| obj.get("system").and_then(Value::as_str));
    if let Some(sys) = sys_text
        && !sys.trim().is_empty()
    {
        blocks.push(DialogueBlock {
            block_key: format!("{key_prefix}:json-sys"),
            kind: DialogueBlockKind::SystemPrefix,
            tool_name: None,
            call_id: None,
            content: sys.to_owned(),
            is_json: false,
            timestamp: ts,
            duration_ms: None,
            is_error: false,
            is_history_context: false,
            detail_tab: CallTraceDetailTab::RawJson,
        });
    }

    // 2. Request `messages` array (`request.messages` or top-level `messages`)
    let messages_arr = obj
        .get("request")
        .and_then(|r| r.get("messages"))
        .and_then(Value::as_array)
        .or_else(|| obj.get("messages").and_then(Value::as_array));
    if let Some(arr) = messages_arr {
        for (idx, m) in arr.iter().enumerate() {
            extract_json_message(key_prefix, idx, m, ts, &mut blocks);
        }
    }

    // 3. Response (`response` object or OpenAI `choices[0].message`)
    if let Some(resp) = obj.get("response").and_then(Value::as_object) {
        if let Some(r) = resp.get("reasoning_content").and_then(Value::as_str)
            && !r.trim().is_empty()
        {
            blocks.push(DialogueBlock {
                block_key: format!("{key_prefix}:json-resp-think"),
                kind: DialogueBlockKind::Thinking,
                tool_name: None,
                call_id: None,
                content: r.to_owned(),
                is_json: false,
                timestamp: ts,
                duration_ms: dur,
                is_error: false,
                is_history_context: false,
                detail_tab: CallTraceDetailTab::RawJson,
            });
        }
        if let Some(c) = resp.get("content").and_then(Value::as_str)
            && !c.trim().is_empty()
        {
            blocks.push(DialogueBlock {
                block_key: format!("{key_prefix}:json-resp-content"),
                kind: DialogueBlockKind::AssistantReply,
                tool_name: None,
                call_id: None,
                content: c.to_owned(),
                is_json: false,
                timestamp: ts,
                duration_ms: dur,
                is_error: false,
                is_history_context: false,
                detail_tab: CallTraceDetailTab::RawJson,
            });
        }
        if let Some(tcs) = resp.get("tool_calls").and_then(Value::as_array) {
            for (tc_idx, tc) in tcs.iter().enumerate() {
                push_json_tool_call(
                    &format!("{key_prefix}:json-resp-tc-{tc_idx}"),
                    tc,
                    ts,
                    dur,
                    &mut blocks,
                );
            }
        }
    } else if let Some(choice_msg) = obj
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
    {
        extract_json_message(key_prefix, 9999, choice_msg, ts, &mut blocks);
    }

    if let Some(err) = obj.get("error").and_then(Value::as_str)
        && !err.trim().is_empty()
    {
        blocks.push(DialogueBlock {
            block_key: format!("{key_prefix}:json-err"),
            kind: DialogueBlockKind::ErrorNotice,
            tool_name: None,
            call_id: None,
            content: err.to_owned(),
            is_json: false,
            timestamp: ts,
            duration_ms: dur,
            is_error: true,
            is_history_context: false,
            detail_tab: CallTraceDetailTab::RawJson,
        });
    }

    (!blocks.is_empty()).then_some(blocks)
}

fn extract_json_message(
    key_prefix: &str,
    idx: usize,
    m: &Value,
    ts: DateTime<Utc>,
    out: &mut Vec<DialogueBlock>,
) {
    let Some(obj) = m.as_object() else {
        return;
    };
    let role = obj.get("role").and_then(Value::as_str).unwrap_or("user");
    if let Some(r) = obj.get("reasoning_content").and_then(Value::as_str)
        && !r.trim().is_empty()
    {
        out.push(DialogueBlock {
            block_key: format!("{key_prefix}:json-m-{idx}-think"),
            kind: DialogueBlockKind::Thinking,
            tool_name: None,
            call_id: None,
            content: r.to_owned(),
            is_json: false,
            timestamp: ts,
            duration_ms: None,
            is_error: false,
            is_history_context: false,
            detail_tab: CallTraceDetailTab::RawJson,
        });
    }
    if let Some(content_val) = obj.get("content") {
        match content_val {
            Value::String(text) if !text.trim().is_empty() => {
                let kind = match role {
                    "system" => DialogueBlockKind::SystemPrefix,
                    "assistant" => DialogueBlockKind::AssistantReply,
                    "tool" => DialogueBlockKind::ToolResultOutput,
                    _ => DialogueBlockKind::UserInput,
                };
                out.push(DialogueBlock {
                    block_key: format!("{key_prefix}:json-m-{idx}"),
                    kind,
                    tool_name: obj
                        .get("tool_name")
                        .or_else(|| obj.get("name"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    call_id: obj
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    content: text.clone(),
                    is_json: role == "tool" && looks_like_json_structure(text),
                    timestamp: ts,
                    duration_ms: None,
                    is_error: false,
                    is_history_context: false,
                    detail_tab: CallTraceDetailTab::RawJson,
                });
            }
            Value::Array(parts) => {
                for (p_idx, part) in parts.iter().enumerate() {
                    let ptype = part.get("type").and_then(Value::as_str).unwrap_or("text");
                    let bkey = format!("{key_prefix}:json-m-{idx}-p-{p_idx}");
                    match ptype {
                        "thinking" => {
                            if let Some(t) = part
                                .get("thinking")
                                .or_else(|| part.get("text"))
                                .and_then(Value::as_str)
                            {
                                out.push(DialogueBlock {
                                    block_key: bkey,
                                    kind: DialogueBlockKind::Thinking,
                                    tool_name: None,
                                    call_id: None,
                                    content: t.to_owned(),
                                    is_json: false,
                                    timestamp: ts,
                                    duration_ms: None,
                                    is_error: false,
                                    is_history_context: false,
                                    detail_tab: CallTraceDetailTab::RawJson,
                                });
                            }
                        }
                        "tool_use" => push_json_tool_call(&bkey, part, ts, None, out),
                        "tool_result" => {
                            let body = part
                                .get("content")
                                .map(|c| match c {
                                    Value::String(s) => s.clone(),
                                    other => serde_json::to_string_pretty(other)
                                        .unwrap_or_else(|_| other.to_string()),
                                })
                                .unwrap_or_default();
                            out.push(DialogueBlock {
                                block_key: bkey,
                                kind: DialogueBlockKind::ToolResultOutput,
                                tool_name: part
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                                call_id: part
                                    .get("tool_use_id")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                                is_json: looks_like_json_structure(&body),
                                content: body,
                                timestamp: ts,
                                duration_ms: None,
                                is_error: part
                                    .get("is_error")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                                is_history_context: false,
                                detail_tab: CallTraceDetailTab::RawJson,
                            });
                        }
                        _ => {
                            if let Some(t) = part.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                let kind = if role == "assistant" {
                                    DialogueBlockKind::AssistantReply
                                } else {
                                    DialogueBlockKind::UserInput
                                };
                                out.push(DialogueBlock {
                                    block_key: bkey,
                                    kind,
                                    tool_name: None,
                                    call_id: None,
                                    content: t.to_owned(),
                                    is_json: false,
                                    timestamp: ts,
                                    duration_ms: None,
                                    is_error: false,
                                    is_history_context: false,
                                    detail_tab: CallTraceDetailTab::RawJson,
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(tcs) = obj.get("tool_calls").and_then(Value::as_array) {
        for (tc_idx, tc) in tcs.iter().enumerate() {
            push_json_tool_call(
                &format!("{key_prefix}:json-m-{idx}-tc-{tc_idx}"),
                tc,
                ts,
                None,
                out,
            );
        }
    }
}

fn push_json_tool_call(
    block_key: &str,
    tc: &Value,
    ts: DateTime<Utc>,
    dur: Option<u64>,
    out: &mut Vec<DialogueBlock>,
) {
    let name = tc
        .get("name")
        .or_else(|| tc.get("function").and_then(|f| f.get("name")))
        .and_then(Value::as_str)
        .unwrap_or("tool")
        .to_owned();
    let call_id = tc
        .get("call_id")
        .or_else(|| tc.get("id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let args_val = tc
        .get("arguments")
        .or_else(|| tc.get("input"))
        .or_else(|| tc.get("function").and_then(|f| f.get("arguments")));
    let content = match args_val {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or_else(|| s.clone()),
        Some(other) => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
        None => "{}".to_owned(),
    };
    out.push(DialogueBlock {
        block_key: block_key.to_owned(),
        kind: DialogueBlockKind::ToolCallInput,
        tool_name: Some(name),
        call_id,
        content,
        is_json: true,
        timestamp: ts,
        duration_ms: dur,
        is_error: false,
        is_history_context: false,
        detail_tab: CallTraceDetailTab::RawJson,
    });
}
