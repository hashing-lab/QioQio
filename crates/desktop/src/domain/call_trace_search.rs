//! Domain model & pure algorithms for Call Trace V2:
//! - Incremental multi-turn message delta deduplication (`build_rendered_trace_turns`)
//! - Generic JSON conversation extraction (`extract_dialogue_blocks_from_json`)
//! - Full-trace UTF-8/CJK-safe case-insensitive search (`search_call_trace`, `find_case_insensitive_ranges`)
//! - Local wall-clock timestamp, comma-separated token, and compact duration formatters.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use chrono::{DateTime, Local, Utc};
use qioqio_core::{ChatMessage, FinishReason, Role};
use serde_json::Value;

use crate::i18n::{Locale, tr};

use super::call_trace::{
    CallTraceDetailTab, CallTraceItem, LlmCallTraceEntry, SessionCallTrace, ToolTraceEntry,
};

/// Top-level presentation mode for the Call Trace Inspector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CallTraceViewMode {
    /// Continuous chronological rendered conversation stream (default).
    #[default]
    Stream,
    /// Single-call 4-tab deep inspector (Request / Response / Tools / Raw JSON).
    Detail,
}

impl CallTraceViewMode {
    pub const ALL: [Self; 2] = [Self::Stream, Self::Detail];

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Stream => tr(locale, "Conversation", "对话流"),
            Self::Detail => tr(locale, "Inspector", "单次详情"),
        }
    }
}

/// Display filter toggles exposed via the Call Trace display options popover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceDisplayOptions {
    pub show_system_prefix: bool,
    pub show_history_context: bool,
    pub show_thinking: bool,
    pub show_tools: bool,
    pub only_matched_calls: bool,
}

impl Default for TraceDisplayOptions {
    fn default() -> Self {
        Self {
            show_system_prefix: true,
            show_history_context: false,
            show_thinking: true,
            show_tools: true,
            only_matched_calls: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishBadgeTone {
    Success,
    Accent,
    Warning,
    Danger,
    Muted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogueBlockKind {
    SystemPrefix,
    UserInput,
    Thinking,
    AssistantReply,
    ToolCallInput,
    ToolResultOutput,
    ErrorNotice,
    ExternalPayload,
}

impl DialogueBlockKind {
    #[must_use]
    pub const fn primary_label(self, locale: Locale) -> &'static str {
        match self {
            Self::SystemPrefix => tr(locale, "System Prefix", "系统提示词"),
            Self::UserInput => tr(locale, "User", "用户输入"),
            Self::Thinking => tr(locale, "Thinking", "思考过程"),
            Self::AssistantReply => tr(locale, "Assistant", "助手回复"),
            Self::ToolCallInput => tr(locale, "Tool Call", "工具调用"),
            Self::ToolResultOutput => tr(locale, "Tool Result", "工具结果"),
            Self::ErrorNotice => tr(locale, "Error", "调用错误"),
            Self::ExternalPayload => tr(locale, "Event", "外部事件"),
        }
    }

    #[must_use]
    pub const fn sub_label(self, locale: Locale) -> Option<&'static str> {
        match self {
            Self::ToolCallInput => Some(tr(locale, "Input", "输入")),
            Self::ToolResultOutput => Some(tr(locale, "Output", "输出")),
            _ => None,
        }
    }
}

/// A single rendered semantic dialogue block inside a Call Trace turn (or Raw JSON dialogue preview).
#[derive(Clone, Debug, PartialEq)]
pub struct DialogueBlock {
    pub block_key: String,
    pub kind: DialogueBlockKind,
    pub tool_name: Option<String>,
    pub call_id: Option<String>,
    pub content: String,
    pub is_json: bool,
    pub timestamp: DateTime<Utc>,
    pub duration_ms: Option<u64>,
    pub is_error: bool,
    pub is_history_context: bool,
    pub detail_tab: CallTraceDetailTab,
}

/// A chronological turn rendered in the Call Trace Conversation Stream.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedTraceTurn {
    pub item_id: String,
    pub seq: u64,
    pub is_llm_call: bool,
    pub role: String,
    pub model: String,
    pub finish_badge_en: &'static str,
    pub finish_badge_zh: &'static str,
    pub finish_tone: FinishBadgeTone,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub reasoning_tokens: u64,
    pub duration_ms: u64,
    pub ttft_ms: Option<u64>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub is_error: bool,
    pub is_summary_fallback: bool,
    pub system_prefix_block: Option<DialogueBlock>,
    pub history_blocks: Vec<DialogueBlock>,
    pub input_blocks: Vec<DialogueBlock>,
    pub output_blocks: Vec<DialogueBlock>,
}

impl RenderedTraceTurn {
    #[must_use]
    pub const fn finish_badge(&self, locale: Locale) -> &'static str {
        match locale {
            Locale::EnUs => self.finish_badge_en,
            Locale::ZhCn => self.finish_badge_zh,
        }
    }

    pub fn all_blocks(&self) -> impl Iterator<Item = &DialogueBlock> {
        self.system_prefix_block
            .iter()
            .chain(self.history_blocks.iter())
            .chain(self.input_blocks.iter())
            .chain(self.output_blocks.iter())
    }
}

/// A single ordered search match within the active Call Trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceSearchHit {
    pub item_id: String,
    pub block_key: String,
    pub in_history: bool,
    pub is_system_prefix: bool,
    pub detail_tab: CallTraceDetailTab,
    pub match_index_in_block: usize,
}

/// Full-trace search results for a query string.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TraceSearchIndex {
    pub query: String,
    pub hits: Vec<TraceSearchHit>,
    pub hit_count_by_item: HashMap<String, usize>,
    pub hit_count_by_block: HashMap<String, usize>,
}

impl TraceSearchIndex {
    #[must_use]
    pub fn total_hits(&self) -> usize {
        self.hits.len()
    }

    #[must_use]
    pub fn hits_for_item(&self, item_id: &str) -> usize {
        self.hit_count_by_item.get(item_id).copied().unwrap_or(0)
    }

    #[must_use]
    pub fn hits_for_block(&self, block_key: &str) -> usize {
        self.hit_count_by_block.get(block_key).copied().unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HighlightSegmentKind {
    Plain,
    Match,
    ActiveMatch,
}

/// Builds chronological conversation turns from a `SessionCallTrace`, deduplicating
/// repeated request history across consecutive calls of the same role and correlating
/// `events.jsonl` tool execution durations & timestamps onto `ToolResultOutput` blocks.
#[must_use]
pub fn build_rendered_trace_turns(trace: &SessionCallTrace) -> Vec<RenderedTraceTurn> {
    let mut tool_by_call_id: HashMap<&str, &ToolTraceEntry> = HashMap::new();
    for item in &trace.items {
        if let CallTraceItem::ToolExecution(t) = item
            && !t.call_id.is_empty()
        {
            tool_by_call_id.insert(t.call_id.as_str(), t);
        }
    }

    let mut consumed_tool_ids: HashSet<String> = HashSet::new();
    let mut prev_call_by_role: HashMap<String, &LlmCallTraceEntry> = HashMap::new();
    let mut turns: Vec<RenderedTraceTurn> = Vec::new();
    let mut standalone_seq = 0u64;

    for item in &trace.items {
        match item {
            CallTraceItem::LlmCall(call) => {
                let prev = prev_call_by_role.get(&call.role).copied();
                let delta_start = compute_request_delta_start(prev, call);
                let turn = build_llm_turn(call, delta_start, &tool_by_call_id, &mut consumed_tool_ids);
                prev_call_by_role.insert(call.role.clone(), call);
                turns.push(turn);
            }
            CallTraceItem::ToolExecution(tool) => {
                // If already correlated into a subsequent LLM call's `Input -> Tool Result`, skip
                // duplicating it; otherwise surface it cleanly (e.g., final tool call or ACP-only).
                let will_be_consumed = is_tool_consumed_by_later_llm(trace, tool);
                if consumed_tool_ids.contains(&tool.id) || will_be_consumed {
                    continue;
                }
                standalone_seq += 1;
                let args_pretty = serde_json::to_string_pretty(&tool.arguments)
                    .unwrap_or_else(|_| tool.arguments.to_string());
                let mut input_blocks = vec![DialogueBlock {
                    block_key: format!("{}:args", tool.id),
                    kind: DialogueBlockKind::ToolCallInput,
                    tool_name: Some(tool.tool_name.clone()),
                    call_id: Some(tool.call_id.clone()),
                    content: args_pretty,
                    is_json: true,
                    timestamp: tool.timestamp,
                    duration_ms: tool.duration_ms,
                    is_error: false,
                    is_history_context: false,
                    detail_tab: CallTraceDetailTab::Request,
                }];
                let mut output_blocks = Vec::new();
                if let Some(ref out) = tool.output {
                    let is_json = looks_like_json_structure(out);
                    output_blocks.push(DialogueBlock {
                        block_key: format!("{}:out", tool.id),
                        kind: DialogueBlockKind::ToolResultOutput,
                        tool_name: Some(tool.tool_name.clone()),
                        call_id: Some(tool.call_id.clone()),
                        content: out.clone(),
                        is_json,
                        timestamp: tool.timestamp,
                        duration_ms: tool.duration_ms,
                        is_error: tool.is_error,
                        is_history_context: false,
                        detail_tab: CallTraceDetailTab::Response,
                    });
                } else {
                    input_blocks[0].is_error = tool.is_error;
                }
                turns.push(RenderedTraceTurn {
                    item_id: tool.id.clone(),
                    seq: standalone_seq,
                    is_llm_call: false,
                    role: tool.tool_name.clone(),
                    model: tool.call_id.clone(),
                    finish_badge_en: if tool.is_error { "Error" } else { "Tool" },
                    finish_badge_zh: if tool.is_error { "错误" } else { "工具执行" },
                    finish_tone: if tool.is_error {
                        FinishBadgeTone::Danger
                    } else {
                        FinishBadgeTone::Accent
                    },
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_tokens: 0,
                    reasoning_tokens: 0,
                    duration_ms: tool.duration_ms.unwrap_or(0),
                    ttft_ms: None,
                    started_at: tool.timestamp,
                    finished_at: tool.timestamp,
                    is_error: tool.is_error,
                    is_summary_fallback: false,
                    system_prefix_block: None,
                    history_blocks: Vec::new(),
                    input_blocks,
                    output_blocks,
                });
            }
            CallTraceItem::ExternalEvent(ev) => {
                standalone_seq += 1;
                let is_json = looks_like_json_structure(&ev.body);
                turns.push(RenderedTraceTurn {
                    item_id: ev.id.clone(),
                    seq: standalone_seq,
                    is_llm_call: false,
                    role: ev.kind_badge.clone(),
                    model: ev.title.clone(),
                    finish_badge_en: if ev.is_error { "Error" } else { "Event" },
                    finish_badge_zh: if ev.is_error { "错误" } else { "事件" },
                    finish_tone: if ev.is_error {
                        FinishBadgeTone::Danger
                    } else {
                        FinishBadgeTone::Muted
                    },
                    input_tokens: 0,
                    output_tokens: 0,
                    cached_tokens: 0,
                    reasoning_tokens: 0,
                    duration_ms: 0,
                    ttft_ms: None,
                    started_at: ev.timestamp,
                    finished_at: ev.timestamp,
                    is_error: ev.is_error,
                    is_summary_fallback: false,
                    system_prefix_block: None,
                    history_blocks: Vec::new(),
                    input_blocks: Vec::new(),
                    output_blocks: vec![DialogueBlock {
                        block_key: format!("{}:ext", ev.id),
                        kind: DialogueBlockKind::ExternalPayload,
                        tool_name: Some(ev.kind_badge.clone()),
                        call_id: None,
                        content: ev.body.clone(),
                        is_json,
                        timestamp: ev.timestamp,
                        duration_ms: None,
                        is_error: ev.is_error,
                        is_history_context: false,
                        detail_tab: CallTraceDetailTab::Response,
                    }],
                });
            }
        }
    }

    turns
}

fn is_tool_consumed_by_later_llm(trace: &SessionCallTrace, tool: &ToolTraceEntry) -> bool {
    if tool.call_id.is_empty() {
        return false;
    }
    trace.items.iter().any(|it| match it {
        CallTraceItem::LlmCall(c) => c.request.messages.iter().any(|m| {
            m.role == Role::Tool
                && m.tool_call_id
                    .as_ref()
                    .is_some_and(|cid| cid.as_str() == tool.call_id)
        }),
        _ => false,
    })
}

fn compute_request_delta_start(
    prev: Option<&LlmCallTraceEntry>,
    cur: &LlmCallTraceEntry,
) -> usize {
    let Some(prev) = prev else {
        return 0;
    };
    let prev_msgs = &prev.request.messages;
    let cur_msgs = &cur.request.messages;
    let shared_max = prev_msgs.len().min(cur_msgs.len());
    let mut delta = 0usize;
    while delta < shared_max && messages_match(&prev_msgs[delta], &cur_msgs[delta]) {
        delta += 1;
    }
    // If the immediately following message in `cur` is the Assistant turn just produced by
    // `prev.response`, treat it as already-seen history so `cur`'s Input starts cleanly at the
    // new ToolResult / User message (mirroring Call 05 output -> Call 06 input).
    if delta == prev_msgs.len()
        && delta < cur_msgs.len()
        && cur_msgs[delta].role == Role::Assistant
        && let Some(ref prev_resp) = prev.response
    {
        let same_content = cur_msgs[delta].content == prev_resp.content;
        let same_calls = cur_msgs[delta].tool_calls.len() == prev_resp.tool_calls.len()
            && cur_msgs[delta]
                .tool_calls
                .iter()
                .zip(prev_resp.tool_calls.iter())
                .all(|(a, b)| a.call_id == b.call_id && a.name == b.name);
        if same_content && same_calls {
            delta += 1;
        }
    }
    delta
}

fn messages_match(a: &ChatMessage, b: &ChatMessage) -> bool {
    a.role == b.role
        && a.content == b.content
        && a.tool_call_id == b.tool_call_id
        && a.tool_name == b.tool_name
        && a.tool_calls.len() == b.tool_calls.len()
}

fn build_llm_turn(
    call: &LlmCallTraceEntry,
    delta_start: usize,
    tool_by_call_id: &HashMap<&str, &ToolTraceEntry>,
    consumed_tool_ids: &mut HashSet<String>,
) -> RenderedTraceTurn {
    let usage = call.usage();
    let finished_at = call.finished_at.unwrap_or(call.started_at);
    let (finish_badge_en, finish_badge_zh, finish_tone) = classify_finish_badge(call);

    let system_prefix_block = if !call.request.static_system_prefix.is_empty() {
        Some(DialogueBlock {
            block_key: format!("{}:sys", call.id),
            kind: DialogueBlockKind::SystemPrefix,
            tool_name: None,
            call_id: None,
            content: call.request.static_system_prefix.clone(),
            is_json: false,
            timestamp: call.started_at,
            duration_ms: None,
            is_error: false,
            is_history_context: false,
            detail_tab: CallTraceDetailTab::Request,
        })
    } else {
        None
    };

    let mut history_blocks = Vec::new();
    let mut input_blocks = Vec::new();

    for (idx, msg) in call.request.messages.iter().enumerate() {
        let is_hist = idx < delta_start;
        let target = if is_hist {
            &mut history_blocks
        } else {
            &mut input_blocks
        };
        push_chat_message_blocks(
            &call.id,
            idx,
            msg,
            call.started_at,
            is_hist,
            tool_by_call_id,
            consumed_tool_ids,
            target,
        );
    }

    let mut output_blocks = Vec::new();
    if let Some(ref err) = call.error {
        output_blocks.push(DialogueBlock {
            block_key: format!("{}:out-err", call.id),
            kind: DialogueBlockKind::ErrorNotice,
            tool_name: None,
            call_id: None,
            content: err.clone(),
            is_json: false,
            timestamp: finished_at,
            duration_ms: Some(call.duration_ms),
            is_error: true,
            is_history_context: false,
            detail_tab: CallTraceDetailTab::Response,
        });
    }
    if let Some(ref resp) = call.response {
        if let Some(ref reasoning) = resp.reasoning_content
            && !reasoning.trim().is_empty()
        {
            output_blocks.push(DialogueBlock {
                block_key: format!("{}:out-thinking", call.id),
                kind: DialogueBlockKind::Thinking,
                tool_name: None,
                call_id: None,
                content: reasoning.clone(),
                is_json: false,
                timestamp: finished_at,
                duration_ms: Some(call.duration_ms),
                is_error: false,
                is_history_context: false,
                detail_tab: CallTraceDetailTab::Response,
            });
        }
        if !resp.content.trim().is_empty() {
            output_blocks.push(DialogueBlock {
                block_key: format!("{}:out-reply", call.id),
                kind: DialogueBlockKind::AssistantReply,
                tool_name: None,
                call_id: None,
                content: resp.content.clone(),
                is_json: false,
                timestamp: finished_at,
                duration_ms: Some(call.duration_ms),
                is_error: false,
                is_history_context: false,
                detail_tab: CallTraceDetailTab::Response,
            });
        }
        for (tc_idx, tc) in resp.tool_calls.iter().enumerate() {
            let pretty = serde_json::to_string_pretty(&tc.arguments)
                .unwrap_or_else(|_| tc.arguments.to_string());
            output_blocks.push(DialogueBlock {
                block_key: format!("{}:out-tc-{tc_idx}", call.id),
                kind: DialogueBlockKind::ToolCallInput,
                tool_name: Some(tc.name.clone()),
                call_id: Some(tc.call_id.as_str().to_owned()),
                content: pretty,
                is_json: true,
                timestamp: finished_at,
                duration_ms: Some(call.duration_ms),
                is_error: false,
                is_history_context: false,
                detail_tab: CallTraceDetailTab::Response,
            });
        }
    }

    RenderedTraceTurn {
        item_id: call.id.clone(),
        seq: call.seq,
        is_llm_call: true,
        role: call.role.clone(),
        model: call.effective_model().to_owned(),
        finish_badge_en,
        finish_badge_zh,
        finish_tone,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cached_tokens: usage.cached_tokens,
        reasoning_tokens: usage.reasoning_tokens,
        duration_ms: call.duration_ms,
        ttft_ms: call.ttft_ms,
        started_at: call.started_at,
        finished_at,
        is_error: call.has_error(),
        is_summary_fallback: call.is_summary_fallback,
        system_prefix_block,
        history_blocks,
        input_blocks,
        output_blocks,
    }
}

#[allow(clippy::too_many_arguments)]
fn push_chat_message_blocks(
    call_id: &str,
    idx: usize,
    msg: &ChatMessage,
    default_ts: DateTime<Utc>,
    is_history_context: bool,
    tool_by_call_id: &HashMap<&str, &ToolTraceEntry>,
    consumed_tool_ids: &mut HashSet<String>,
    out: &mut Vec<DialogueBlock>,
) {
    match msg.role {
        Role::System => {
            if !msg.content.trim().is_empty() {
                out.push(DialogueBlock {
                    block_key: format!("{call_id}:in-msg-{idx}"),
                    kind: DialogueBlockKind::SystemPrefix,
                    tool_name: None,
                    call_id: None,
                    content: msg.content.clone(),
                    is_json: false,
                    timestamp: default_ts,
                    duration_ms: None,
                    is_error: false,
                    is_history_context,
                    detail_tab: CallTraceDetailTab::Request,
                });
            }
        }
        Role::User => {
            if !msg.content.trim().is_empty() {
                out.push(DialogueBlock {
                    block_key: format!("{call_id}:in-msg-{idx}"),
                    kind: DialogueBlockKind::UserInput,
                    tool_name: None,
                    call_id: None,
                    content: msg.content.clone(),
                    is_json: false,
                    timestamp: default_ts,
                    duration_ms: None,
                    is_error: false,
                    is_history_context,
                    detail_tab: CallTraceDetailTab::Request,
                });
            }
        }
        Role::Assistant => {
            if let Some(ref r) = msg.reasoning_content
                && !r.trim().is_empty()
            {
                out.push(DialogueBlock {
                    block_key: format!("{call_id}:in-msg-{idx}-think"),
                    kind: DialogueBlockKind::Thinking,
                    tool_name: None,
                    call_id: None,
                    content: r.clone(),
                    is_json: false,
                    timestamp: default_ts,
                    duration_ms: None,
                    is_error: false,
                    is_history_context,
                    detail_tab: CallTraceDetailTab::Request,
                });
            }
            if !msg.content.trim().is_empty() {
                out.push(DialogueBlock {
                    block_key: format!("{call_id}:in-msg-{idx}"),
                    kind: DialogueBlockKind::AssistantReply,
                    tool_name: None,
                    call_id: None,
                    content: msg.content.clone(),
                    is_json: false,
                    timestamp: default_ts,
                    duration_ms: None,
                    is_error: false,
                    is_history_context,
                    detail_tab: CallTraceDetailTab::Request,
                });
            }
            for (tc_idx, tc) in msg.tool_calls.iter().enumerate() {
                let pretty = serde_json::to_string_pretty(&tc.arguments)
                    .unwrap_or_else(|_| tc.arguments.to_string());
                out.push(DialogueBlock {
                    block_key: format!("{call_id}:in-msg-{idx}-tc-{tc_idx}"),
                    kind: DialogueBlockKind::ToolCallInput,
                    tool_name: Some(tc.name.clone()),
                    call_id: Some(tc.call_id.as_str().to_owned()),
                    content: pretty,
                    is_json: true,
                    timestamp: default_ts,
                    duration_ms: None,
                    is_error: false,
                    is_history_context,
                    detail_tab: CallTraceDetailTab::Request,
                });
            }
        }
        Role::Tool => {
            let cid = msg.tool_call_id.as_ref().map(|c| c.as_str().to_owned());
            let matched_tool = cid
                .as_deref()
                .and_then(|c| tool_by_call_id.get(c).copied());
            if let Some(t) = matched_tool {
                consumed_tool_ids.insert(t.id.clone());
            }
            let tool_name = msg
                .tool_name
                .clone()
                .or_else(|| matched_tool.map(|t| t.tool_name.clone()));
            let ts = matched_tool.map_or(default_ts, |t| t.timestamp);
            let dur = matched_tool.and_then(|t| t.duration_ms);
            let is_err = matched_tool.is_some_and(|t| t.is_error);
            let is_json = looks_like_json_structure(&msg.content);
            out.push(DialogueBlock {
                block_key: format!("{call_id}:in-msg-{idx}"),
                kind: DialogueBlockKind::ToolResultOutput,
                tool_name,
                call_id: cid,
                content: msg.content.clone(),
                is_json,
                timestamp: ts,
                duration_ms: dur,
                is_error: is_err,
                is_history_context,
                detail_tab: CallTraceDetailTab::Request,
            });
        }
    }
}

fn classify_finish_badge(
    call: &LlmCallTraceEntry,
) -> (&'static str, &'static str, FinishBadgeTone) {
    if call.has_error() {
        return ("Error", "错误", FinishBadgeTone::Danger);
    }
    let Some(ref resp) = call.response else {
        return ("Pending", "进行中", FinishBadgeTone::Muted);
    };
    if !resp.tool_calls.is_empty() || matches!(resp.finish_reason, FinishReason::ToolCalls) {
        return ("Tool Call", "工具调用", FinishBadgeTone::Accent);
    }
    match resp.finish_reason {
        FinishReason::Stop => ("Completed", "正常结束", FinishBadgeTone::Success),
        FinishReason::Length => ("Max Tokens", "达到上限", FinishBadgeTone::Warning),
        FinishReason::ToolCalls => ("Tool Call", "工具调用", FinishBadgeTone::Accent),
        FinishReason::ContentFilter | FinishReason::Other(_) => {
            ("Filtered / Err", "异常中断", FinishBadgeTone::Danger)
        }
    }
}

/// Computes an ordered full-trace search index across rendered turns (respecting history,
/// system prefix, inputs, outputs, and tool metadata).
#[must_use]
pub fn search_call_trace(turns: &[RenderedTraceTurn], query: &str) -> TraceSearchIndex {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return TraceSearchIndex::default();
    }

    let mut index = TraceSearchIndex {
        query: trimmed.to_owned(),
        ..TraceSearchIndex::default()
    };

    for turn in turns {
        for block in turn.all_blocks() {
            let mut count = find_case_insensitive_ranges(&block.content, trimmed).len();
            if count == 0
                && block
                    .tool_name
                    .as_deref()
                    .is_some_and(|n| !find_case_insensitive_ranges(n, trimmed).is_empty())
            {
                count = 1;
            }
            if count == 0 {
                continue;
            }
            for match_idx in 0..count {
                index.hits.push(TraceSearchHit {
                    item_id: turn.item_id.clone(),
                    block_key: block.block_key.clone(),
                    in_history: block.is_history_context,
                    is_system_prefix: block.kind == DialogueBlockKind::SystemPrefix,
                    detail_tab: block.detail_tab,
                    match_index_in_block: match_idx,
                });
            }
            *index
                .hit_count_by_item
                .entry(turn.item_id.clone())
                .or_insert(0) += count;
            *index
                .hit_count_by_block
                .entry(block.block_key.clone())
                .or_insert(0) += count;
        }
    }

    index
}

/// UTF-8 / CJK-safe case-insensitive substring matcher returning non-overlapping byte ranges
/// strictly on valid char boundaries of `haystack`.
#[must_use]
pub fn find_case_insensitive_ranges(haystack: &str, needle: &str) -> Vec<Range<usize>> {
    let needle = needle.trim();
    if haystack.is_empty() || needle.is_empty() {
        return Vec::new();
    }
    let needle_lower: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_lower.is_empty() {
        return Vec::new();
    }

    // Fast ASCII path when both strings are pure ASCII.
    if haystack.is_ascii() && needle.is_ascii() {
        let h_bytes = haystack.as_bytes();
        let n_bytes: Vec<u8> = needle.bytes().map(|b| b.to_ascii_lowercase()).collect();
        let n_len = n_bytes.len();
        if n_len > h_bytes.len() {
            return Vec::new();
        }
        let mut ranges = Vec::new();
        let mut i = 0usize;
        while i + n_len <= h_bytes.len() {
            if h_bytes[i..i + n_len]
                .iter()
                .zip(n_bytes.iter())
                .all(|(&a, &b)| a.to_ascii_lowercase() == b)
            {
                ranges.push(i..i + n_len);
                i += n_len;
            } else {
                i += 1;
            }
        }
        return ranges;
    }

    // General Unicode path preserving original haystack byte offsets.
    let mut lowered: Vec<(char, usize, usize)> = Vec::with_capacity(haystack.len());
    for (byte_idx, ch) in haystack.char_indices() {
        let end = byte_idx + ch.len_utf8();
        for lc in ch.to_lowercase() {
            lowered.push((lc, byte_idx, end));
        }
    }
    let n_len = needle_lower.len();
    if n_len > lowered.len() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut i = 0usize;
    while i + n_len <= lowered.len() {
        if lowered[i..i + n_len]
            .iter()
            .zip(needle_lower.iter())
            .all(|((c, _, _), nc)| *c == *nc)
        {
            let start = lowered[i].1;
            let end = lowered[i + n_len - 1].2;
            if haystack.is_char_boundary(start) && haystack.is_char_boundary(end) {
                ranges.push(start..end);
            }
            i += n_len;
        } else {
            i += 1;
        }
    }
    ranges
}

/// Splits `text` into plain / match / active-match segments for inline highlight rendering.
#[must_use]
pub fn split_highlight_segments(
    text: &str,
    query: &str,
    active_match_index: Option<usize>,
) -> Vec<(Range<usize>, HighlightSegmentKind)> {
    let ranges = find_case_insensitive_ranges(text, query);
    if ranges.is_empty() {
        return vec![(0..text.len(), HighlightSegmentKind::Plain)];
    }
    let mut out = Vec::with_capacity(ranges.len() * 2 + 1);
    let mut cursor = 0usize;
    for (idx, r) in ranges.into_iter().enumerate() {
        if r.start > cursor {
            out.push((cursor..r.start, HighlightSegmentKind::Plain));
        }
        let kind = if active_match_index == Some(idx) {
            HighlightSegmentKind::ActiveMatch
        } else {
            HighlightSegmentKind::Match
        };
        out.push((r.clone(), kind));
        cursor = r.end;
    }
    if cursor < text.len() {
        out.push((cursor..text.len(), HighlightSegmentKind::Plain));
    }
    out
}

/// Formats a UTC timestamp in the user's local timezone as `HH:MM:SS` (`10:50:32`).
#[must_use]
pub fn format_local_hms(dt: DateTime<Utc>) -> String {
    dt.with_timezone(&Local).format("%H:%M:%S").to_string()
}

/// Formats a UTC timestamp in the user's local timezone as `YYYY/M/D HH:MM:SS` (`2026/12/9 10:50:32`).
#[must_use]
pub fn format_local_datetime(dt: DateTime<Utc>) -> String {
    dt.with_timezone(&Local)
        .format("%Y/%-m/%-d %H:%M:%S")
        .to_string()
}

/// Formats an integer with thousands commas (`53,036`, `1,688,042`).
#[must_use]
pub fn format_comma_u64(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        let rem = bytes.len() - i;
        if i > 0 && rem.is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Formats duration compactly (`420ms`, `5.80s`, `17.4s`, `1m 12s`).
#[must_use]
pub fn format_duration_compact(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 10_000 {
        format!("{:.2}s", ms as f64 / 1_000.0)
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// Maps internal trace role names (`worker`, `subagent`, `reviewer`) to readable labels.
#[must_use]
pub fn format_role_label(role: &str, locale: Locale) -> String {
    match role.trim().to_ascii_lowercase().as_str() {
        "worker" | "main" | "primary" | "" => tr(locale, "Main", "主会话").to_owned(),
        "subagent" | "child" => tr(locale, "Subagent", "子智能体").to_owned(),
        "reviewer" | "blind_reviewer" => tr(locale, "Reviewer", "盲审").to_owned(),
        "compactor" | "compact" => tr(locale, "Compactor", "上下文压缩").to_owned(),
        other => other.to_owned(),
    }
}

pub(super) fn looks_like_json_structure(raw: &str) -> bool {
    let t = raw.trim();
    (t.starts_with('{') || t.starts_with('['))
        && serde_json::from_str::<Value>(t)
            .is_ok_and(|v| matches!(v, Value::Object(_) | Value::Array(_)))
}

#[cfg(test)]
#[path = "call_trace_search_tests.rs"]
mod tests;
