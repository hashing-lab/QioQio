use std::time::Duration;

use genai::chat::{
    CacheControl, ChatMessage as GenaiMessage, ChatOptions, ChatRequest, ContentPart,
    MessageContent, ReasoningEffort as GenaiReasoningEffort, Tool, ToolCall, ToolResponse,
};
use serde_json::{Value, json};

use qioqio_core::{
    CacheMode, ChatMessage, LlmRequest, ReasoningEffort, Role, ToolCallSpec, ToolSpec,
    canonicalize_json_value, last_real_user_message_index,
};

use super::OPAQUE_STATE_VERSION;
use super::config::{
    AnthropicEffortRelayMode, GenaiProviderConfig, MinEffortFloorScope,
    current_thinking_budget_tokens,
};
use crate::reasoning_guard::{
    classify_request_tier, current_reasoning_guard_tier, effort_label,
};

fn canonical_tool_schema(spec: &ToolSpec) -> Value {
    if spec.parameters_schema.is_empty() {
        json!({
            "type": "object",
            "properties": {}
        })
    } else if spec
        .parameters_schema
        .get("type")
        .and_then(Value::as_str)
        .is_some()
        || spec
            .parameters_schema
            .get("properties")
            .and_then(Value::as_object)
            .is_some()
        || spec.parameters_schema.contains_key("anyOf")
        || spec.parameters_schema.contains_key("oneOf")
    {
        let mut map = serde_json::Map::new();
        for (k, v) in &spec.parameters_schema {
            map.insert(k.clone(), canonicalize_json_value(v));
        }
        if !map.contains_key("type") && map.contains_key("properties") {
            map.insert("type".to_owned(), json!("object"));
        }
        Value::Object(map)
    } else {
        // Defensive fallback: wrap legacy flat property maps as a Draft-7 object schema so
        // strict providers (DeepSeek/Anthropic/OpenAI) never reject reserved root keys like `/title`.
        let mut props = serde_json::Map::new();
        for (k, v) in &spec.parameters_schema {
            props.insert(k.clone(), canonicalize_json_value(v));
        }
        json!({
            "type": "object",
            "properties": Value::Object(props)
        })
    }
}

/// Workaround for `jeremychone/rust-genai#224`: `genai 0.7.5` unconditionally rewrites any tool
/// named `"web_search"` into a provider built-in server tool (`web_search_20250305` on Anthropic,
/// `{"type": "web_search"}` on OpenAI Responses), dropping our `input_schema` and causing the
/// Anthropic streamer to skip `server_tool_use` / `web_search_tool_result` blocks so search results
/// vanish from history. Aliasing `"web_search"` <-> `"web_search_query"` at the wire boundary keeps
/// our client `WebSearchTool` executing reliably with full history persistence and zero prefix drift.
pub(super) const WEB_SEARCH_CANONICAL_NAME: &str = "web_search";
pub(super) const WEB_SEARCH_WIRE_ALIAS: &str = "web_search_query";

pub(super) fn encode_wire_tool_name(name: &str) -> String {
    if name == WEB_SEARCH_CANONICAL_NAME {
        WEB_SEARCH_WIRE_ALIAS.to_owned()
    } else {
        name.to_owned()
    }
}

pub(super) fn decode_wire_tool_name(name: &str) -> String {
    if name == WEB_SEARCH_WIRE_ALIAS {
        WEB_SEARCH_CANONICAL_NAME.to_owned()
    } else {
        name.to_owned()
    }
}

fn to_genai_tool(spec: &ToolSpec) -> Tool {
    Tool::new(encode_wire_tool_name(&spec.name))
        .with_description(spec.description.clone())
        .with_schema(canonical_tool_schema(spec))
}

fn extract_thought_signatures(opaque_state: Option<&Value>) -> Vec<String> {
    let Some(val) = opaque_state else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(arr) = val.get("thought_signatures").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str()
                && !s.is_empty()
            {
                out.push(s.to_owned());
            }
        }
    }
    if let Some(single) = val.get("thoughtSignature").and_then(Value::as_str)
        && !single.is_empty()
    {
        out.push(single.to_owned());
    }
    if let Some(single) = val.get("thought_signature").and_then(Value::as_str)
        && !single.is_empty()
    {
        out.push(single.to_owned());
    }
    out
}

fn to_genai_tool_call(call: &ToolCallSpec, include_thought_signatures: bool) -> ToolCall {
    let sigs = if include_thought_signatures {
        extract_thought_signatures(call.opaque_state.as_ref())
    } else {
        Vec::new()
    };
    ToolCall {
        call_id: call.call_id.as_str().to_owned(),
        fn_name: encode_wire_tool_name(&call.name),
        fn_arguments: canonicalize_json_value(&call.arguments),
        thought_signatures: (!sigs.is_empty()).then_some(sigs),
    }
}

fn sanitize_anthropic_assistant_parts(parts: Vec<ContentPart>) -> Vec<ContentPart> {
    let has_reasoning = parts
        .iter()
        .any(|p| matches!(p, ContentPart::ReasoningContent(r) if !r.is_empty()));
    if has_reasoning {
        return parts;
    }
    parts
        .into_iter()
        .filter_map(|part| match part {
            ContentPart::ThoughtSignature(_) => None,
            ContentPart::ToolCall(mut tc) => {
                tc.thought_signatures = None;
                Some(ContentPart::ToolCall(tc))
            }
            other => Some(other),
        })
        .collect()
}

fn to_genai_tool_response(msg: &ChatMessage) -> ToolResponse {
    let call_id = msg
        .tool_call_id
        .as_ref()
        .map(|id| id.as_str().to_owned())
        .unwrap_or_default();
    let mut response = ToolResponse::new(call_id, msg.content.clone());
    if let Some(tool_name) = &msg.tool_name {
        response = response.with_fn_name(encode_wire_tool_name(tool_name));
    }
    response
}

fn to_genai_message(msg: &ChatMessage) -> GenaiMessage {
    to_genai_message_inner(msg, false, true)
}

fn to_genai_message_for_openai(msg: &ChatMessage, include_unsigned_reasoning: bool) -> GenaiMessage {
    to_genai_message_inner(msg, false, include_unsigned_reasoning)
}

fn to_genai_message_for_anthropic(msg: &ChatMessage) -> GenaiMessage {
    to_genai_message_inner(msg, true, true)
}

fn to_genai_message_inner(
    msg: &ChatMessage,
    strip_unpaired_signatures: bool,
    include_unsigned_reasoning: bool,
) -> GenaiMessage {
    match msg.role {
        Role::System => GenaiMessage::system(msg.content.clone()),
        Role::User => GenaiMessage::user(msg.content.clone()),
        Role::Tool => GenaiMessage::from(to_genai_tool_response(msg)),
        Role::Assistant => {
            let allow_reasoning = include_unsigned_reasoning || msg.has_thought_signature();
            if let Some(opaque) = &msg.opaque_state
                && opaque.get("genai_v").and_then(Value::as_u64) == Some(OPAQUE_STATE_VERSION)
                && let Some(parts_val) = opaque.get("parts")
                && let Ok(mut parts) = serde_json::from_value::<Vec<ContentPart>>(parts_val.clone())
                && !parts.is_empty()
            {
                for part in &mut parts {
                    if let ContentPart::ToolCall(tc) = part {
                        tc.fn_name = encode_wire_tool_name(&tc.fn_name);
                    }
                }
                if !allow_reasoning {
                    parts.retain(|part| !matches!(part, ContentPart::ReasoningContent(_)));
                }
                let parts = if strip_unpaired_signatures {
                    sanitize_anthropic_assistant_parts(parts)
                } else {
                    parts
                };
                if !parts.is_empty() {
                    return GenaiMessage::assistant(MessageContent::from_parts(parts));
                }
            }

            let has_reasoning = allow_reasoning
                && msg
                    .reasoning_content
                    .as_deref()
                    .is_some_and(|r| !r.is_empty());
            let include_sigs = !strip_unpaired_signatures || has_reasoning;

            let turn_sigs = if include_sigs {
                extract_thought_signatures(msg.opaque_state.as_ref())
            } else {
                Vec::new()
            };
            let tool_calls: Vec<ToolCall> = msg
                .tool_calls
                .iter()
                .map(|call| to_genai_tool_call(call, include_sigs))
                .collect();

            if !turn_sigs.is_empty()
                && msg.content.is_empty()
                && !has_reasoning
                && !tool_calls.is_empty()
            {
                return GenaiMessage::assistant_tool_calls_with_thoughts(tool_calls, turn_sigs);
            }

            let mut parts: Vec<ContentPart> = turn_sigs
                .into_iter()
                .map(ContentPart::ThoughtSignature)
                .collect();
            if allow_reasoning
                && let Some(reasoning) = &msg.reasoning_content
                && !reasoning.is_empty()
            {
                parts.push(ContentPart::ReasoningContent(reasoning.clone()));
            }
            if !msg.content.is_empty() {
                parts.push(ContentPart::Text(msg.content.clone()));
            }
            for tc in tool_calls {
                parts.push(ContentPart::ToolCall(tc));
            }

            if parts.is_empty() {
                GenaiMessage::assistant("")
            } else {
                GenaiMessage::assistant(MessageContent::from_parts(parts))
            }
        }
    }
}

/// Coalesces consecutive `Role::Tool` and `Role::User` messages into a single `GenaiMessage`
/// for Anthropic Messages API compliance.
///
/// Anthropic strictly requires:
/// 1. Every `tool_use` in an `assistant` turn to be matched by its `tool_result` in the single
///    immediately following `user` turn (so parallel tool results cannot be split across multiple
///    consecutive `user` messages), and
/// 2. `tool_result` blocks to precede any trailing `text` blocks inside that same `user` turn.
///
/// `genai`'s Anthropic adapter already serializes `ChatRole::Tool` with multiple `ToolResponse`
/// and `Text` parts into one `{"role": "user", "content": [tool_result..., text...]}` message.
struct PendingAnthropicUserTurn {
    tool_responses: Vec<ContentPart>,
    text_parts: Vec<String>,
}

impl PendingAnthropicUserTurn {
    fn new() -> Self {
        Self {
            tool_responses: Vec::new(),
            text_parts: Vec::new(),
        }
    }

    fn flush(&mut self, out: &mut Vec<GenaiMessage>) {
        if self.tool_responses.is_empty() && self.text_parts.is_empty() {
            return;
        }
        if !self.tool_responses.is_empty() {
            let mut parts = std::mem::take(&mut self.tool_responses);
            for text in self.text_parts.drain(..) {
                if !text.is_empty() {
                    parts.push(ContentPart::Text(text));
                }
            }
            out.push(GenaiMessage::tool(MessageContent::from_parts(parts)));
            return;
        }
        if self.text_parts.len() == 1 {
            let text = self.text_parts.remove(0);
            out.push(GenaiMessage::user(text));
            return;
        }
        let non_empty: Vec<ContentPart> = self
            .text_parts
            .drain(..)
            .filter(|t| !t.is_empty())
            .map(ContentPart::Text)
            .collect();
        if non_empty.is_empty() {
            out.push(GenaiMessage::user(""));
        } else {
            out.push(GenaiMessage::user(MessageContent::from_parts(non_empty)));
        }
    }
}

pub(super) fn map_messages_for_anthropic(messages: &[ChatMessage]) -> Vec<GenaiMessage> {
    let mut out = Vec::with_capacity(messages.len() + 1);
    let mut pending = PendingAnthropicUserTurn::new();
    let mut seen_non_system = false;
    for msg in messages {
        match msg.role {
            Role::System => {
                // `genai` hoists all System messages out of Anthropic's `messages[]` array into
                // top-level `system`, so do not split an adjacent user/tool turn across them.
                out.push(to_genai_message(msg));
            }
            Role::Assistant => {
                pending.flush(&mut out);
                if !seen_non_system {
                    // Anthropic Messages API (and Anthropic-compatible gateways such as GLM-5.3)
                    // strictly require `messages[0].role == "user"`. After M05 compaction, when
                    // the kept recent tail starts directly with an Assistant tool-call turn (no
                    // preceding User/plugin_context message), prepend a deterministic User anchor
                    // so the wire request is never rejected with HTTP 400 (code 1214).
                    out.push(GenaiMessage::user(
                        "[Continued from compacted session summary above.]",
                    ));
                    seen_non_system = true;
                }
                out.push(to_genai_message_for_anthropic(msg));
            }
            Role::Tool => {
                seen_non_system = true;
                pending
                    .tool_responses
                    .push(ContentPart::ToolResponse(to_genai_tool_response(msg)));
            }
            Role::User => {
                seen_non_system = true;
                pending.text_parts.push(msg.content.clone());
            }
        }
    }
    pending.flush(&mut out);
    out
}

/// Returns `true` when a `WrapUp` turn masks all tools (`visible_tool_mask = Some(empty)`) on a
/// request that still carries the worker's original tool list, so we can keep `tools` on the wire
/// alongside `tool_choice: none` to preserve 100% of the prior worker conversation KV-cache.
///
/// Strictly scoped to `WrapUp` turns (never `Synthesizer` or `Council`).
pub(super) fn should_preserve_wrapup_tools(
    req: &LlmRequest,
    tool_choice_none_allowed: bool,
) -> bool {
    if !tool_choice_none_allowed || req.tools.is_empty() {
        return false;
    }
    if !req
        .visible_tool_mask
        .as_ref()
        .is_some_and(std::collections::BTreeSet::is_empty)
    {
        return false;
    }
    let tier = current_reasoning_guard_tier().unwrap_or_else(|| classify_request_tier(req));
    matches!(tier, crate::reasoning_guard::ReasoningGuardTier::WrapUp)
}

pub(super) fn is_tool_choice_none_unsupported_error(err: &genai::Error) -> bool {
    let raw = err.to_string();
    let lower = raw.to_ascii_lowercase();
    let mentions_field = lower.contains("tool_choice")
        || lower.contains("toolchoice")
        || (lower.contains("tools") && lower.contains("none"));
    if !mentions_field {
        return false;
    }
    let is_client_4xx = lower.contains("400")
        || lower.contains("422")
        || lower.contains("invalid_request")
        || lower.contains("bad request");
    if !is_client_4xx {
        return false;
    }
    lower.contains("not supported")
        || lower.contains("unsupported")
        || lower.contains("not allowed")
        || lower.contains("unknown")
        || lower.contains("unrecognized")
        || lower.contains("invalid")
        || lower.contains("unexpected")
        || lower.contains("cannot be")
        || lower.contains("must be")
        || lower.contains("not permitted")
        || lower.contains("thinking")
}

pub(super) fn is_tool_choice_required_unsupported_error(err: &genai::Error) -> bool {
    let raw = err.to_string();
    let lower = raw.to_ascii_lowercase();
    let mentions_field = lower.contains("tool_choice")
        || lower.contains("toolchoice")
        || (lower.contains("tools") && (lower.contains("required") || lower.contains("any")));
    if !mentions_field {
        return false;
    }
    let is_client_4xx = lower.contains("400")
        || lower.contains("422")
        || lower.contains("invalid_request")
        || lower.contains("bad request");
    if !is_client_4xx {
        return false;
    }
    lower.contains("thinking")
        || lower.contains("not supported")
        || lower.contains("unsupported")
        || lower.contains("not allowed")
        || lower.contains("not enabled")
        || lower.contains("may not be")
        || lower.contains("cannot be")
        || lower.contains("invalid")
        || lower.contains("incompatible")
        || raw.contains("不支持")
}

pub(super) fn map_messages_for_openai(messages: &[ChatMessage]) -> Vec<GenaiMessage> {
    let mut out = Vec::with_capacity(messages.len());
    let mut pending_tool: Option<ToolResponse> = None;
    let last_real_user_idx = last_real_user_message_index(messages);
    for (idx, msg) in messages.iter().enumerate() {
        // Coalesce append-only `plugin_context` notes emitted immediately after `Role::Tool`
        // onto that trailing `ToolResponse` content. This preserves both strict append-only
        // SWA KV-cache prefix immutability AND OpenAI/DeepSeek V3.2 interleaved thinking
        // (`last_user_idx` never advances mid-tool-loop on synthetic plugin context).
        if msg.role == Role::User
            && msg.plugin_context_source().is_some()
            && let Some(tool_resp) = pending_tool.as_mut()
        {
            if !msg.content.is_empty() {
                if !tool_resp.content.is_empty() {
                    tool_resp.content.push_str("\n\n");
                }
                tool_resp.content.push_str(&msg.content);
            }
            continue;
        }
        if let Some(tool_resp) = pending_tool.take() {
            out.push(GenaiMessage::from(tool_resp));
        }
        if msg.role == Role::Tool {
            pending_tool = Some(to_genai_tool_response(msg));
        } else if msg.role == Role::Assistant {
            // Preserve intra-turn `reasoning_content` (after the latest genuine user turn)
            // for providers such as DeepSeek V3.2 / Kimi-K2 interleaved thinking-with-tools,
            // while stripping unsigned `reasoning_content` from prior completed user turns so
            // historical reasoning never bloats or poisons subsequent turns.
            let include_unsigned_reasoning = last_real_user_idx.is_none_or(|u| idx >= u);
            out.push(to_genai_message_for_openai(msg, include_unsigned_reasoning));
        } else {
            out.push(to_genai_message(msg));
        }
    }
    if let Some(tool_resp) = pending_tool.take() {
        out.push(GenaiMessage::from(tool_resp));
    }
    out
}

pub(super) fn to_genai_request(
    req: &LlmRequest,
    use_previous_response_id: bool,
    coalesce_anthropic_user_turns: bool,
    preserve_wrapup_tools: bool,
    anthropic_cache_control: Option<CacheControl>,
) -> ChatRequest {
    let mut messages: Vec<GenaiMessage> = if coalesce_anthropic_user_turns {
        map_messages_for_anthropic(&req.messages)
    } else {
        map_messages_for_openai(&req.messages)
    };

    let mut placed_static_cache = false;
    let mut deferred_system_prefix = !req.static_system_prefix.is_empty();
    if coalesce_anthropic_user_turns
        && let Some(ref cc) = anthropic_cache_control
    {
        if deferred_system_prefix {
            messages.insert(0, GenaiMessage::system(req.static_system_prefix.clone()));
            deferred_system_prefix = false;
        }
        if let Some(last_sys) = messages.iter_mut().rev().find(|m| {
            matches!(m.role, genai::chat::ChatRole::System)
                && m.content
                    .joined_texts()
                    .as_deref()
                    .is_some_and(|t| !t.trim().is_empty())
        }) {
            last_sys.options = Some(genai::chat::MessageOptions::from(cc.clone()));
            placed_static_cache = true;
        }
        if let Some(last_turn) = messages.iter_mut().rev().find(|m| {
            matches!(m.role, genai::chat::ChatRole::Tool)
                || (matches!(m.role, genai::chat::ChatRole::User)
                    && (!m.content.is_text_only()
                        || m.content
                            .joined_texts()
                            .as_deref()
                            .is_some_and(|t| !t.trim().is_empty())))
        }) {
            last_turn.options = Some(genai::chat::MessageOptions::from(cc.clone()));
        }
    }

    let mut chat_req = ChatRequest::new(messages);

    if deferred_system_prefix {
        chat_req = chat_req.with_system(req.static_system_prefix.clone());
    }

    let wire_tools: Vec<&ToolSpec> = if preserve_wrapup_tools {
        req.tools.iter().collect()
    } else {
        req.effective_tools()
    };
    if !wire_tools.is_empty() {
        let mut tools: Vec<Tool> = wire_tools.into_iter().map(to_genai_tool).collect();
        if coalesce_anthropic_user_turns
            && !placed_static_cache
            && let Some(ref cc) = anthropic_cache_control
            && let Some(last_tool) = tools.last_mut()
        {
            last_tool.cache_control = Some(cc.clone());
        }
        chat_req = chat_req.with_tools(tools);
    }

    if use_previous_response_id
        && let Some(prev_id) = req
            .messages
            .iter()
            .rev()
            .filter(|m| m.role == Role::Assistant)
            .find_map(|m| {
                m.opaque_state
                    .as_ref()
                    .and_then(|v| v.get("response_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
    {
        chat_req = chat_req.with_previous_response_id(prev_id).with_store(true);
    }

    chat_req
}

fn effort_rank(effort: ReasoningEffort) -> u8 {
    match effort {
        ReasoningEffort::Zero => 0,
        ReasoningEffort::Minimal => 1,
        ReasoningEffort::Low => 2,
        ReasoningEffort::Medium => 3,
        ReasoningEffort::High => 4,
        ReasoningEffort::Max => 5,
    }
}

pub(super) fn clamp_min_effort(
    effort: ReasoningEffort,
    floor: Option<ReasoningEffort>,
    scope: MinEffortFloorScope,
    has_tools: bool,
) -> ReasoningEffort {
    // `Minimal` is reserved for urgent salvage retries that must stay at low deliberation
    // even when a provider-level `min_reasoning_effort` floor is active for normal turns.
    if effort == ReasoningEffort::Minimal {
        return effort;
    }
    if scope == MinEffortFloorScope::ToolTurns && !has_tools {
        return effort;
    }
    match floor {
        Some(min_eff) if effort_rank(effort) < effort_rank(min_eff) => min_eff,
        _ => effort,
    }
}

pub(super) fn clamp_effort_bounds(
    effort: ReasoningEffort,
    floor: Option<ReasoningEffort>,
    ceiling: Option<ReasoningEffort>,
    scope: MinEffortFloorScope,
    has_tools: bool,
) -> ReasoningEffort {
    if effort == ReasoningEffort::Minimal {
        return effort;
    }
    let after_floor = clamp_min_effort(effort, floor, scope, has_tools);
    match ceiling {
        Some(max_eff) if effort_rank(after_floor) > effort_rank(max_eff) => max_eff,
        _ => after_floor,
    }
}

fn anthropic_effort_label(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Zero | ReasoningEffort::Minimal | ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::Max => "max",
    }
}

fn map_reasoning_effort(effort: ReasoningEffort) -> GenaiReasoningEffort {
    match effort {
        ReasoningEffort::Zero => GenaiReasoningEffort::Zero,
        ReasoningEffort::Minimal => GenaiReasoningEffort::Minimal,
        ReasoningEffort::Low => GenaiReasoningEffort::Low,
        ReasoningEffort::Medium => GenaiReasoningEffort::Medium,
        ReasoningEffort::High => GenaiReasoningEffort::High,
        ReasoningEffort::Max => GenaiReasoningEffort::Max,
    }
}

pub(super) fn resolved_anthropic_cache_control(
    req: &LlmRequest,
    config: &GenaiProviderConfig,
    coalesce_anthropic_user_turns: bool,
) -> Option<CacheControl> {
    if !coalesce_anthropic_user_turns {
        return None;
    }
    req.cache_hint
        .as_ref()
        .or(config.default_cache_hint.as_ref())
        .and_then(|hint| map_cache_mode(hint.mode))
}

fn map_cache_mode(mode: CacheMode) -> Option<CacheControl> {
    match mode {
        CacheMode::Off => None,
        CacheMode::Ephemeral => Some(CacheControl::Ephemeral),
        CacheMode::Ephemeral5m => Some(CacheControl::Ephemeral5m),
        CacheMode::Ephemeral1h => Some(CacheControl::Ephemeral1h),
    }
}

/// Returns `true` when a gateway rejection error indicates that `thinking.budget_tokens` is
/// unsupported or disallowed on the target endpoint/model.
pub(super) fn is_budget_tokens_unsupported_error(err: &genai::Error) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    let mentions_budget =
        lower.contains("thinking.budget_tokens") || lower.contains("budget_tokens");
    if !mentions_budget {
        return false;
    }
    lower.contains("not supported")
        || lower.contains("unsupported")
        || lower.contains("not allowed")
        || lower.contains("unknown")
        || lower.contains("unrecognized")
        || lower.contains("invalid")
        || lower.contains("unexpected")
        || lower.contains("cannot be")
        || lower.contains("must be")
}

/// Returns `true` when a gateway rejection error indicates that `medium` reasoning effort
/// is unsupported on the target endpoint/model (e.g. mandatory-thinking endpoints that only
/// accept `low`, `high`, or `max`).
pub(super) fn is_medium_effort_unsupported_error(err: &genai::Error) -> bool {
    let raw = err.to_string();
    let lower = raw.to_ascii_lowercase();
    let is_client_400 = lower.contains("400") || lower.contains("invalid_request_error");
    if !is_client_400 {
        return false;
    }
    let mentions_reasoning = lower.contains("effort")
        || lower.contains("thinking")
        || raw.contains("思考");
    if !mentions_reasoning {
        return false;
    }
    let lists_low_high_without_medium =
        lower.contains("low") && lower.contains("high") && !lower.contains("medium");
    let rejects_medium_explicitly = lower.contains("medium")
        && (lower.contains("not supported")
            || lower.contains("unsupported")
            || lower.contains("invalid")
            || lower.contains("not allowed")
            || raw.contains("不支持")
            || raw.contains("无效"));
    lists_low_high_without_medium || rejects_medium_explicitly
}

/// Constructed `ChatOptions` alongside wire metadata needed for capability fallback and
/// observation attribution.
pub(super) struct BuiltChatOptions {
    pub options: ChatOptions,
    pub sent_budget_tokens: bool,
    pub sent_tool_choice_none: bool,
    pub sent_tool_choice_required: bool,
    pub sent_medium_effort: bool,
    pub wire_effort_label: Option<String>,
}

/// `max_tokens` is the output ceiling decided by the caller ([`crate::output_ceiling`]):
/// `None` omits the field so the server applies the model's own maximum.
#[allow(clippy::too_many_arguments)]
pub(super) fn to_genai_options(
    req: &LlmRequest,
    config: &GenaiProviderConfig,
    streaming: bool,
    max_tokens: Option<u32>,
    budget_tokens_allowed: bool,
    preserve_wrapup_tools: bool,
    force_tool_choice_allowed: bool,
    medium_effort_allowed: bool,
) -> BuiltChatOptions {
    let mut opts = ChatOptions::default()
        .with_capture_reasoning_content(config.capture_reasoning_content)
        .with_normalize_reasoning_content(config.normalize_reasoning_content);
    // Keep the raw body on non-streaming responses: a tool call cut off by the output
    // ceiling fails to parse, and the body is the only way to recognize that.
    if !streaming {
        opts = opts.with_capture_raw_body(true);
    }

    if streaming {
        opts = opts
            .with_capture_usage(true)
            .with_capture_content(true)
            .with_capture_tool_calls(true);
        if let Some(header_ms) = config.handshake_timeout_ms.or(req.timeout_ms) {
            opts = opts.with_stream_header_timeout(Duration::from_millis(header_ms));
        }
        if let Some(read_ms) = config.stream_idle_timeout_ms.or(req.timeout_ms) {
            opts = opts.with_stream_read_timeout(Duration::from_millis(read_ms));
        }
    }

    if let Some(max_tokens) = max_tokens {
        opts = opts.with_max_tokens(max_tokens);
    }

    let wire = config.resolve_wire_settings(&req.model);
    let has_tools = !req.effective_tools().is_empty();
    let effective_floor = match wire.min_effort_floor_scope {
        MinEffortFloorScope::All => wire.min_reasoning_effort,
        MinEffortFloorScope::ToolTurns => has_tools.then_some(wire.min_reasoning_effort).flatten(),
    };
    let requested_budget_tokens = match req.reasoning_effort {
        Some(ReasoningEffort::Zero) => None,
        Some(ReasoningEffort::Minimal) => wire
            .thinking_budget_tokens
            .and_then(|b| b.wrapup)
            .filter(|&tokens| tokens > 0)
            .filter(|&tokens| max_tokens.is_none_or(|m| m > tokens)),
        _ => current_thinking_budget_tokens()
            .or_else(|| {
                let tier = current_reasoning_guard_tier()
                    .unwrap_or_else(|| classify_request_tier(req));
                wire.thinking_budget_tokens.and_then(|b| b.for_tier(tier))
            })
            .filter(|&tokens| tokens > 0)
            .filter(|&tokens| max_tokens.is_none_or(|m| m > tokens)),
    };
    let active_budget_tokens = if budget_tokens_allowed {
        requested_budget_tokens
    } else {
        None
    };

    let relay_anthropic_effort = wire.anthropic_effort_relay
        == AnthropicEffortRelayMode::OutputConfigEffort
        && config.uses_anthropic_adapter(&req.model);
    let mut sent_budget_tokens = false;
    let mut sent_tool_choice_none = false;
    let mut sent_tool_choice_required = false;
    let mut sent_medium_effort = false;
    let mut wire_effort_label: Option<String> = None;
    let mut extra_body_map = serde_json::Map::new();

    if let Some(raw_effort) = req.reasoning_effort.or(effective_floor) {
        let mut effort = clamp_effort_bounds(
            raw_effort,
            effective_floor,
            wire.max_reasoning_effort,
            wire.min_effort_floor_scope,
            has_tools,
        );
        if !medium_effort_allowed && effort == ReasoningEffort::Medium {
            effort = ReasoningEffort::High;
        }
        sent_medium_effort = effort == ReasoningEffort::Medium;
        if relay_anthropic_effort {
            let label = anthropic_effort_label(effort);
            wire_effort_label = Some(label.to_owned());
            if let Some(budget) = active_budget_tokens {
                sent_budget_tokens = true;
                extra_body_map.insert("output_config".to_owned(), json!({ "effort": label }));
                extra_body_map.insert(
                    "thinking".to_owned(),
                    json!({ "type": "enabled", "budget_tokens": budget }),
                );
            } else if !budget_tokens_allowed {
                // Gateway previously rejected `thinking.budget_tokens`; emit effort-only via
                // `output_config.effort` without letting `genai` inject legacy `budget_tokens`.
                extra_body_map.insert("output_config".to_owned(), json!({ "effort": label }));
            } else {
                // Avoid emitting `thinking: {"type": "disabled"}` (which mandatory-thinking
                // Anthropic-compatible endpoints reject with HTTP 400) while always relaying
                // standard `output_config.effort` on the wire.
                let mapped = match effort {
                    ReasoningEffort::Zero => GenaiReasoningEffort::Low,
                    other => map_reasoning_effort(other),
                };
                opts = opts.with_reasoning_effort(mapped);
                extra_body_map.insert("output_config".to_owned(), json!({ "effort": label }));
            }
        } else {
            wire_effort_label = Some(effort_label(effort).to_owned());
            if let Some(budget) = active_budget_tokens {
                sent_budget_tokens = true;
                opts = opts.with_reasoning_effort(GenaiReasoningEffort::Budget(budget));
            } else {
                opts = opts.with_reasoning_effort(map_reasoning_effort(effort));
            }
        }
    } else if let Some(budget) = active_budget_tokens {
        sent_budget_tokens = true;
        if relay_anthropic_effort {
            extra_body_map.insert(
                "thinking".to_owned(),
                json!({ "type": "enabled", "budget_tokens": budget }),
            );
        } else {
            opts = opts.with_reasoning_effort(GenaiReasoningEffort::Budget(budget));
        }
    }

    // Anthropic-compatible endpoints reject non-1.0 temperature whenever `thinking.type == "enabled"`.
    if let Some(temp) = req.temperature
        && !(relay_anthropic_effort && sent_budget_tokens)
    {
        opts = opts.with_temperature(f64::from(temp));
    }

    if preserve_wrapup_tools {
        sent_tool_choice_none = true;
        let is_anthropic = config.uses_anthropic_adapter(&req.model);
        let choice_val = if is_anthropic {
            json!({ "type": "none" })
        } else {
            json!("none")
        };
        extra_body_map.insert("tool_choice".to_owned(), choice_val);
    } else if force_tool_choice_allowed
        && has_tools
        && crate::reasoning_guard_obs::is_force_tool_use_active()
    {
        let is_anthropic = config.uses_anthropic_adapter(&req.model);
        // Anthropic Messages API forbids combining forced `tool_choice` with active thinking;
        // emit forced tool selection on OpenAI-compatible gateways and non-thinking Anthropic calls,
        // with automatic HTTP 400 fallback latching in `GenaiLlmProvider`.
        let anthropic_thinking_active = is_anthropic && (sent_budget_tokens || relay_anthropic_effort);
        if !anthropic_thinking_active {
            sent_tool_choice_required = true;
            let choice_val = if is_anthropic {
                json!({ "type": "any" })
            } else {
                json!("required")
            };
            extra_body_map.insert("tool_choice".to_owned(), choice_val);
        }
    }

    if !extra_body_map.is_empty() {
        opts = opts.with_extra_body(Value::Object(extra_body_map));
    }

    if let Some(cache_hint) = req.cache_hint.as_ref().or(config.default_cache_hint.as_ref()) {
        if let Some(cc) = map_cache_mode(cache_hint.mode) {
            opts = opts.with_cache_control(cc);
        }
        if let Some(key) = &cache_hint.cache_key {
            opts = opts.with_prompt_cache_key(key.clone());
        }
    }

    BuiltChatOptions {
        options: opts,
        sent_budget_tokens,
        sent_tool_choice_none,
        sent_tool_choice_required,
        sent_medium_effort,
        wire_effort_label,
    }
}
