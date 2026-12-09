//! Bidirectional protocol translation helpers for `api_proxy.rs`:
//! - Anthropic Messages (`/v1/messages`) <-> OpenAI Chat Completions (with SSE + `tool_use`/`tool_result`)
//! - OpenAI Responses (`/v1/responses`) <-> OpenAI Chat Completions (with SSE + `function_call`/`function_call_output`)
//! - Antigravity anti-abuse hard guard (AGENTS.md redline).

use bytes::Bytes;
use http::{Response, StatusCode};
use http_body_util::{BodyExt, Full};
use serde_json::{Value, json};

use crate::api_proxy::ProxyBoxBody;

/// Hard anti-abuse redline (AGENTS.md): Antigravity (`antigravity` / `agy`) MUST NEVER be
/// reverse-proxied through `qioqiod` `/v1/*`.
#[must_use]
pub(crate) fn is_forbidden_antigravity_id(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("antigravity")
        || lower == "agy"
        || lower.starts_with("agy-")
        || lower.starts_with("agy_")
        || lower.starts_with("agy/")
        || lower.contains("/agy")
}

/// Extracts concatenated plain text from either an OpenAI/Anthropic string or content-block array.
pub(crate) fn extract_text_blocks(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|part| {
                let ty = part.get("type").and_then(Value::as_str).unwrap_or("");
                if ty == "tool_use" || ty == "tool_result" {
                    return None;
                }
                part.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Converts an Anthropic `/v1/messages` request body into an OpenAI `/v1/chat/completions` payload,
/// preserving `system`, `tools`, `tool_choice`, `tool_use`, and `tool_result` blocks.
pub(crate) fn anthropic_messages_to_openai_chat(body: &Value, effective_model: &str) -> Value {
    let mut messages = Vec::new();
    if let Some(sys) = body.get("system") {
        let sys_text = extract_text_blocks(Some(sys));
        if !sys_text.is_empty() {
            messages.push(json!({ "role": "system", "content": sys_text }));
        }
    }
    if let Some(arr) = body.get("messages").and_then(Value::as_array) {
        for m in arr {
            let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
            match m.get("content") {
                Some(Value::Array(blocks)) => {
                    if role == "assistant" {
                        let mut text_parts = Vec::new();
                        let mut tool_calls = Vec::new();
                        for b in blocks {
                            match b.get("type").and_then(Value::as_str) {
                                Some("tool_use") => {
                                    let id = b
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("call_0");
                                    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                                    let input_val = b.get("input").cloned().unwrap_or_else(|| json!({}));
                                    let args_str = serde_json::to_string(&input_val)
                                        .unwrap_or_else(|_| "{}".to_string());
                                    tool_calls.push(json!({
                                        "id": id,
                                        "type": "function",
                                        "function": {
                                            "name": name,
                                            "arguments": args_str,
                                        }
                                    }));
                                }
                                Some("text") => {
                                    if let Some(t) = b.get("text").and_then(Value::as_str)
                                        && !t.is_empty()
                                    {
                                        text_parts.push(t.to_string());
                                    }
                                }
                                _ => {}
                            }
                        }
                        let mut msg = json!({
                            "role": "assistant",
                            "content": if text_parts.is_empty() { Value::Null } else { Value::String(text_parts.join("\n")) },
                        });
                        if !tool_calls.is_empty()
                            && let Some(obj) = msg.as_object_mut()
                        {
                            obj.insert("tool_calls".to_string(), Value::Array(tool_calls));
                        }
                        messages.push(msg);
                    } else {
                        let mut user_texts = Vec::new();
                        for b in blocks {
                            match b.get("type").and_then(Value::as_str) {
                                Some("tool_result") => {
                                    let call_id = b
                                        .get("tool_use_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("call_0");
                                    let out_text = match b.get("content") {
                                        Some(Value::String(s)) => s.clone(),
                                        Some(other) => extract_text_blocks(Some(other)),
                                        None => String::new(),
                                    };
                                    messages.push(json!({
                                        "role": "tool",
                                        "tool_call_id": call_id,
                                        "content": out_text,
                                    }));
                                }
                                Some("text") => {
                                    if let Some(t) = b.get("text").and_then(Value::as_str)
                                        && !t.is_empty()
                                    {
                                        user_texts.push(t.to_string());
                                    }
                                }
                                _ => {}
                            }
                        }
                        if !user_texts.is_empty() {
                            messages.push(json!({
                                "role": "user",
                                "content": user_texts.join("\n"),
                            }));
                        }
                    }
                }
                other => {
                    let text = extract_text_blocks(other);
                    messages.push(json!({ "role": role, "content": text }));
                }
            }
        }
    }

    let mut payload = json!({
        "model": effective_model,
        "messages": messages,
        "max_tokens": body.get("max_tokens").and_then(Value::as_u64).unwrap_or(4096),
        "stream": false,
    });

    if let Some(obj) = payload.as_object_mut() {
        if let Some(temp) = body.get("temperature") {
            obj.insert("temperature".to_string(), temp.clone());
        }
        if let Some(top_p) = body.get("top_p") {
            obj.insert("top_p".to_string(), top_p.clone());
        }
        if let Some(stops) = body.get("stop_sequences") {
            obj.insert("stop".to_string(), stops.clone());
        }
        if let Some(tools) = body.get("tools").and_then(Value::as_array) {
            let mapped: Vec<Value> = tools
                .iter()
                .filter_map(|t| {
                    let name = t.get("name")?.as_str()?;
                    let desc = t.get("description").and_then(Value::as_str).unwrap_or("");
                    let schema = t
                        .get("input_schema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                    Some(json!({
                        "type": "function",
                        "function": {
                            "name": name,
                            "description": desc,
                            "parameters": schema,
                        }
                    }))
                })
                .collect();
            if !mapped.is_empty() {
                obj.insert("tools".to_string(), Value::Array(mapped));
            }
        }
        if let Some(tc) = body.get("tool_choice").and_then(Value::as_object) {
            match tc.get("type").and_then(Value::as_str) {
                Some("auto") => {
                    obj.insert("tool_choice".to_string(), Value::String("auto".to_string()));
                }
                Some("any") => {
                    obj.insert(
                        "tool_choice".to_string(),
                        Value::String("required".to_string()),
                    );
                }
                Some("none") => {
                    obj.insert("tool_choice".to_string(), Value::String("none".to_string()));
                }
                Some("tool") => {
                    if let Some(name) = tc.get("name").and_then(Value::as_str) {
                        obj.insert(
                            "tool_choice".to_string(),
                            json!({"type": "function", "function": {"name": name}}),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    payload
}

/// Converts an OpenAI Chat Completions response (JSON) into an Anthropic Messages response
/// (either JSON or Anthropic SSE event stream when `client_wants_stream == true`), preserving
/// both text and `tool_use` blocks.
pub(crate) async fn convert_openai_chat_response_to_anthropic(
    resp: Response<ProxyBoxBody>,
    effective_model: &str,
    client_wants_stream: bool,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let status = resp.status();
    let collected = resp
        .into_body()
        .collect()
        .await
        .map(http_body_util::Collected::to_bytes)
        .unwrap_or_default();
    if !status.is_success() {
        return build_error_response(
            status,
            &String::from_utf8_lossy(&collected),
            "upstream_error",
            cors,
        );
    }
    let val: Value = serde_json::from_slice(&collected).unwrap_or(Value::Null);
    let choice = val.pointer("/choices/0");
    let text = choice
        .and_then(|c| c.pointer("/message/content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let tool_calls: Vec<(String, String, String)> = choice
        .and_then(|c| c.pointer("/message/tool_calls"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .filter_map(|(idx, tc)| {
                    let func = tc.get("function")?;
                    let name = func.get("name")?.as_str()?.to_string();
                    let args = func
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("{}")
                        .to_string();
                    let id = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("toolu_{idx}_{}", uuid::Uuid::new_v4().simple()));
                    Some((id, name, args))
                })
                .collect()
        })
        .unwrap_or_default();

    let finish_reason = choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(Value::as_str)
        .unwrap_or("stop");
    let stop_reason = if !tool_calls.is_empty() || finish_reason == "tool_calls" {
        "tool_use"
    } else if finish_reason == "length" {
        "max_tokens"
    } else {
        "end_turn"
    };
    let input_tokens = val
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = val
        .pointer("/usage/completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let msg_id = format!("msg_{}", uuid::Uuid::new_v4().simple());

    if client_wants_stream {
        let mut sse = String::new();
        let msg_start = json!({
            "type": "message_start",
            "message": {
                "id": msg_id,
                "type": "message",
                "role": "assistant",
                "model": effective_model,
                "content": [],
                "stop_reason": Value::Null,
                "stop_sequence": Value::Null,
                "usage": {
                    "input_tokens": input_tokens,
                    "output_tokens": 0,
                }
            }
        });
        sse.push_str(&format!("event: message_start\ndata: {msg_start}\n\n"));

        let mut block_idx = 0usize;
        if !text.is_empty() || tool_calls.is_empty() {
            let start = json!({
                "type": "content_block_start",
                "index": block_idx,
                "content_block": { "type": "text", "text": "" },
            });
            sse.push_str(&format!("event: content_block_start\ndata: {start}\n\n"));
            if !text.is_empty() {
                let delta = json!({
                    "type": "content_block_delta",
                    "index": block_idx,
                    "delta": { "type": "text_delta", "text": text },
                });
                sse.push_str(&format!("event: content_block_delta\ndata: {delta}\n\n"));
            }
            let stop = json!({ "type": "content_block_stop", "index": block_idx });
            sse.push_str(&format!("event: content_block_stop\ndata: {stop}\n\n"));
            block_idx += 1;
        }
        for (id, name, args_str) in tool_calls {
            let start = json!({
                "type": "content_block_start",
                "index": block_idx,
                "content_block": {
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": {},
                }
            });
            sse.push_str(&format!("event: content_block_start\ndata: {start}\n\n"));
            let partial = if args_str.trim().is_empty() {
                "{}".to_string()
            } else {
                args_str
            };
            let delta = json!({
                "type": "content_block_delta",
                "index": block_idx,
                "delta": { "type": "input_json_delta", "partial_json": partial },
            });
            sse.push_str(&format!("event: content_block_delta\ndata: {delta}\n\n"));
            let stop = json!({ "type": "content_block_stop", "index": block_idx });
            sse.push_str(&format!("event: content_block_stop\ndata: {stop}\n\n"));
            block_idx += 1;
        }
        let msg_delta = json!({
            "type": "message_delta",
            "delta": { "stop_reason": stop_reason, "stop_sequence": Value::Null },
            "usage": { "output_tokens": output_tokens },
        });
        sse.push_str(&format!("event: message_delta\ndata: {msg_delta}\n\n"));
        sse.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");

        return build_sse_response(sse, cors);
    }

    let mut content = Vec::new();
    if !text.is_empty() || tool_calls.is_empty() {
        content.push(json!({ "type": "text", "text": text }));
    }
    for (id, name, args_str) in tool_calls {
        let parsed_input = serde_json::from_str::<Value>(&args_str).unwrap_or_else(|_| json!({}));
        content.push(json!({
            "type": "tool_use",
            "id": id,
            "name": name,
            "input": parsed_input,
        }));
    }
    build_json_response(
        StatusCode::OK,
        json!({
            "id": msg_id,
            "type": "message",
            "role": "assistant",
            "model": effective_model,
            "content": content,
            "stop_reason": stop_reason,
            "usage": {
                "input_tokens": input_tokens,
                "output_tokens": output_tokens,
            }
        }),
        cors,
    )
}

/// Converts an OpenAI `/v1/responses` request body into an OpenAI `/v1/chat/completions` payload
/// so Codex CLI can invoke Anthropic / Claude OAuth / GLM / DeepSeek / OpenRouter providers.
pub(crate) fn responses_to_openai_chat(body: &Value, effective_model: &str) -> Value {
    let mut messages = Vec::new();
    if let Some(instr) = body
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        messages.push(json!({ "role": "system", "content": instr }));
    }

    match body.get("input") {
        Some(Value::String(s)) => {
            messages.push(json!({ "role": "user", "content": s }));
        }
        Some(Value::Array(items)) => {
            for item in items {
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                match ty {
                    "function_call" => {
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("call_0");
                        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                        let args = item
                            .get("arguments")
                            .and_then(Value::as_str)
                            .unwrap_or("{}");
                        messages.push(json!({
                            "role": "assistant",
                            "content": Value::Null,
                            "tool_calls": [{
                                "id": call_id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": args,
                                }
                            }]
                        }));
                    }
                    "function_call_output" => {
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("call_0");
                        let output = match item.get("output") {
                            Some(Value::String(s)) => s.clone(),
                            Some(other) => serde_json::to_string(other).unwrap_or_default(),
                            None => String::new(),
                        };
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": output,
                        }));
                    }
                    _ => {
                        let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                        let mapped_role = if role == "developer" { "system" } else { role };
                        let text = extract_text_blocks(item.get("content"));
                        if !text.is_empty() {
                            messages.push(json!({ "role": mapped_role, "content": text }));
                        }
                    }
                }
            }
        }
        _ => {}
    }

    let mut payload = json!({
        "model": effective_model,
        "messages": messages,
        "stream": false,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(max_tok) = body
            .get("max_output_tokens")
            .or_else(|| body.get("max_tokens"))
            .and_then(Value::as_u64)
        {
            obj.insert("max_tokens".to_string(), json!(max_tok));
        }
        if let Some(temp) = body.get("temperature") {
            obj.insert("temperature".to_string(), temp.clone());
        }
        if let Some(tools) = body.get("tools").and_then(Value::as_array) {
            let mapped: Vec<Value> = tools
                .iter()
                .filter_map(|t| {
                    if t.get("type").and_then(Value::as_str) != Some("function") {
                        return None;
                    }
                    if let Some(func) = t.get("function") {
                        return Some(json!({ "type": "function", "function": func }));
                    }
                    let name = t.get("name")?.as_str()?;
                    let desc = t.get("description").and_then(Value::as_str).unwrap_or("");
                    let params = t
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                    Some(json!({
                        "type": "function",
                        "function": {
                            "name": name,
                            "description": desc,
                            "parameters": params,
                        }
                    }))
                })
                .collect();
            if !mapped.is_empty() {
                obj.insert("tools".to_string(), Value::Array(mapped));
            }
        }
    }
    payload
}

/// Converts an OpenAI Chat Completions response into an OpenAI Responses API JSON or SSE stream.
pub(crate) async fn convert_openai_chat_to_responses(
    resp: Response<ProxyBoxBody>,
    effective_model: &str,
    client_wants_stream: bool,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let status = resp.status();
    let collected = resp
        .into_body()
        .collect()
        .await
        .map(http_body_util::Collected::to_bytes)
        .unwrap_or_default();
    if !status.is_success() {
        return build_error_response(
            status,
            &String::from_utf8_lossy(&collected),
            "upstream_error",
            cors,
        );
    }

    let val: Value = serde_json::from_slice(&collected).unwrap_or(Value::Null);
    let choice = val.pointer("/choices/0");
    let text = choice
        .and_then(|c| c.pointer("/message/content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let tool_calls: Vec<(String, String, String)> = choice
        .and_then(|c| c.pointer("/message/tool_calls"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .filter_map(|(idx, tc)| {
                    let func = tc.get("function")?;
                    let name = func.get("name")?.as_str()?.to_string();
                    let args = func
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("{}")
                        .to_string();
                    let call_id = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("call_{idx}_{}", uuid::Uuid::new_v4().simple()));
                    Some((call_id, name, args))
                })
                .collect()
        })
        .unwrap_or_default();

    let input_tokens = val
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = val
        .pointer("/usage/completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let resp_id = format!("resp_{}", uuid::Uuid::new_v4().simple());
    let msg_item_id = format!("msg_{}", uuid::Uuid::new_v4().simple());

    let mut output_items = Vec::new();
    if !text.is_empty() || tool_calls.is_empty() {
        output_items.push(json!({
            "id": msg_item_id,
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": text,
                "annotations": [],
            }]
        }));
    }
    let fc_items: Vec<(String, String, String, String)> = tool_calls
        .into_iter()
        .map(|(call_id, name, args)| {
            let item_id = format!("fc_{}", uuid::Uuid::new_v4().simple());
            output_items.push(json!({
                "id": item_id,
                "type": "function_call",
                "status": "completed",
                "call_id": call_id,
                "name": name,
                "arguments": args,
            }));
            (item_id, call_id, name, args)
        })
        .collect();

    let completed_response = json!({
        "id": resp_id,
        "object": "response",
        "status": "completed",
        "model": effective_model,
        "output": output_items,
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "total_tokens": input_tokens + output_tokens,
        }
    });

    if !client_wants_stream {
        return build_json_response(StatusCode::OK, completed_response, cors);
    }

    let mut sse = String::new();
    let created = json!({
        "type": "response.created",
        "response": {
            "id": resp_id,
            "object": "response",
            "status": "in_progress",
            "model": effective_model,
            "output": [],
        }
    });
    sse.push_str(&format!("event: response.created\ndata: {created}\n\n"));

    let mut out_idx = 0usize;
    if !text.is_empty() || fc_items.is_empty() {
        let added = json!({
            "type": "response.output_item.added",
            "output_index": out_idx,
            "item": {
                "id": msg_item_id,
                "type": "message",
                "status": "in_progress",
                "role": "assistant",
                "content": [],
            }
        });
        sse.push_str(&format!("event: response.output_item.added\ndata: {added}\n\n"));
        if !text.is_empty() {
            let delta = json!({
                "type": "response.output_text.delta",
                "item_id": msg_item_id,
                "output_index": out_idx,
                "content_index": 0,
                "delta": text,
            });
            sse.push_str(&format!("event: response.output_text.delta\ndata: {delta}\n\n"));
        }
        let text_done = json!({
            "type": "response.output_text.done",
            "item_id": msg_item_id,
            "output_index": out_idx,
            "content_index": 0,
            "text": text,
        });
        sse.push_str(&format!("event: response.output_text.done\ndata: {text_done}\n\n"));
        let item_done = json!({
            "type": "response.output_item.done",
            "output_index": out_idx,
            "item": {
                "id": msg_item_id,
                "type": "message",
                "status": "completed",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": text, "annotations": [] }],
            }
        });
        sse.push_str(&format!("event: response.output_item.done\ndata: {item_done}\n\n"));
        out_idx += 1;
    }

    for (item_id, call_id, name, args) in fc_items {
        let added = json!({
            "type": "response.output_item.added",
            "output_index": out_idx,
            "item": {
                "id": item_id,
                "type": "function_call",
                "status": "in_progress",
                "call_id": call_id,
                "name": name,
                "arguments": "",
            }
        });
        sse.push_str(&format!("event: response.output_item.added\ndata: {added}\n\n"));
        let arg_delta = json!({
            "type": "response.function_call_arguments.delta",
            "item_id": item_id,
            "output_index": out_idx,
            "delta": args,
        });
        sse.push_str(&format!(
            "event: response.function_call_arguments.delta\ndata: {arg_delta}\n\n"
        ));
        let arg_done = json!({
            "type": "response.function_call_arguments.done",
            "item_id": item_id,
            "output_index": out_idx,
            "arguments": args,
        });
        sse.push_str(&format!(
            "event: response.function_call_arguments.done\ndata: {arg_done}\n\n"
        ));
        let item_done = json!({
            "type": "response.output_item.done",
            "output_index": out_idx,
            "item": {
                "id": item_id,
                "type": "function_call",
                "status": "completed",
                "call_id": call_id,
                "name": name,
                "arguments": args,
            }
        });
        sse.push_str(&format!("event: response.output_item.done\ndata: {item_done}\n\n"));
        out_idx += 1;
    }

    let done = json!({
        "type": "response.completed",
        "response": completed_response,
    });
    sse.push_str(&format!("event: response.completed\ndata: {done}\n\n"));
    build_sse_response(sse, cors)
}

fn build_json_response(
    status: StatusCode,
    body: Value,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let mut builder = Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "application/json");
    if let Some(cors) = cors {
        for (k, v) in cors {
            builder = builder.header(k, v);
        }
    }
    let bytes = Bytes::from(serde_json::to_vec(&body).unwrap_or_default());
    builder.body(Full::new(bytes).boxed_unsync()).unwrap()
}

fn build_sse_response(
    sse: String,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "text/event-stream")
        .header(http::header::CACHE_CONTROL, "no-cache");
    if let Some(cors) = cors {
        for (k, v) in cors {
            builder = builder.header(k, v);
        }
    }
    builder
        .body(Full::new(Bytes::from(sse)).boxed_unsync())
        .unwrap()
}

fn build_error_response(
    status: StatusCode,
    message: &str,
    err_type: &str,
    cors: Option<Vec<(&'static str, String)>>,
) -> Response<ProxyBoxBody> {
    build_json_response(
        status,
        json!({
            "error": {
                "message": message,
                "type": err_type,
                "code": status.as_u16(),
            }
        }),
        cors,
    )
}
