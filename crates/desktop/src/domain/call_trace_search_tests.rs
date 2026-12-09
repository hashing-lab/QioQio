use super::*;
use crate::domain::call_trace::{TraceLlmRequest, TraceLlmResponse};
use crate::domain::call_trace_json_dialogue::extract_dialogue_blocks_from_json;
use qioqio_core::{TokenUsage, ToolCallId, ToolCallSpec};
use serde_json::json;

fn sample_trace() -> SessionCallTrace {
    let t1 = DateTime::parse_from_rfc3339("2026-12-09T02:50:32Z")
        .unwrap()
        .with_timezone(&Utc);
    let t2 = DateTime::parse_from_rfc3339("2026-12-09T02:50:38Z")
        .unwrap()
        .with_timezone(&Utc);

    let tc = ToolCallSpec {
        call_id: ToolCallId::from_string("tc-1"),
        name: "Bash".to_owned(),
        arguments: json!({"command": "git status"}),
        opaque_state: None,
    };
    let call1 = LlmCallTraceEntry {
        id: "call-1".to_owned(),
        seq: 1,
        started_at: t1,
        finished_at: Some(t1),
        duration_ms: 5800,
        ttft_ms: Some(320),
        role: "worker".to_owned(),
        provider_id: "anthropic".to_owned(),
        stream: true,
        request: TraceLlmRequest {
            model: "claude-sonnet-4".to_owned(),
            prefix_hash: "abc".to_owned(),
            static_system_prefix: "System rules".to_owned(),
            messages: vec![ChatMessage::user("当前仓库干净吗")],
            tools: Vec::new(),
            visible_tools: Vec::new(),
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        },
        response: Some(TraceLlmResponse {
            model: "claude-sonnet-4".to_owned(),
            content: String::new(),
            reasoning_content: Some("Let me check git worktree status.".to_owned()),
            tool_calls: vec![tc.clone()],
            usage: TokenUsage {
                input_tokens: 53_036,
                output_tokens: 279,
                cached_tokens: 0,
                cache_creation_tokens: 0,
                reasoning_tokens: 60,
            },
            finish_reason: FinishReason::ToolCalls,
        }),
        error: None,
        is_summary_fallback: false,
        message_count_hint: 1,
        raw_json: "{}".to_owned(),
    };

    let tool_exec = ToolTraceEntry {
        id: "tool-1".to_owned(),
        call_id: "tc-1".to_owned(),
        tool_name: "Bash".to_owned(),
        timestamp: t2,
        arguments: json!({"command": "git status"}),
        output: Some("{\"clean\": true}".to_owned()),
        is_error: false,
        duration_ms: Some(174),
        raw_json: "{}".to_owned(),
    };

    let mut assistant_msg = ChatMessage::assistant("");
    assistant_msg.tool_calls = vec![tc];
    let tool_msg =
        ChatMessage::tool_result(ToolCallId::from_string("tc-1"), "Bash", "{\"clean\": true}");

    let call2 = LlmCallTraceEntry {
        id: "call-2".to_owned(),
        seq: 2,
        started_at: t2,
        finished_at: Some(t2),
        duration_ms: 17_400,
        ttft_ms: Some(400),
        role: "worker".to_owned(),
        provider_id: "anthropic".to_owned(),
        stream: true,
        request: TraceLlmRequest {
            model: "claude-sonnet-4".to_owned(),
            prefix_hash: "abc".to_owned(),
            static_system_prefix: "System rules".to_owned(),
            messages: vec![ChatMessage::user("当前仓库干净吗"), assistant_msg, tool_msg],
            tools: Vec::new(),
            visible_tools: Vec::new(),
            reasoning_effort: None,
            cache_hint: None,
            temperature: None,
            max_tokens: None,
            timeout_ms: None,
        },
        response: Some(TraceLlmResponse {
            model: "claude-sonnet-4".to_owned(),
            content: "当前仓库干净，无未提交变更。".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 53_662,
                output_tokens: 920,
                cached_tokens: 50_000,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
            },
            finish_reason: FinishReason::Stop,
        }),
        error: None,
        is_summary_fallback: false,
        message_count_hint: 3,
        raw_json: "{}".to_owned(),
    };

    SessionCallTrace {
        items: vec![
            CallTraceItem::LlmCall(Box::new(call1)),
            CallTraceItem::ToolExecution(Box::new(tool_exec)),
            CallTraceItem::LlmCall(Box::new(call2)),
        ],
        llm_call_count: 2,
        tool_call_count: 1,
        ..SessionCallTrace::default()
    }
}

#[test]
fn incremental_delta_deduplicates_history_and_correlates_tool_duration() {
    let trace = sample_trace();
    let turns = build_rendered_trace_turns(&trace);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].history_blocks.len(), 0);
    assert_eq!(turns[0].input_blocks.len(), 1);
    assert_eq!(turns[0].input_blocks[0].kind, DialogueBlockKind::UserInput);
    assert_eq!(turns[0].output_blocks.len(), 2);
    assert_eq!(turns[0].output_blocks[0].kind, DialogueBlockKind::Thinking);
    assert_eq!(turns[0].output_blocks[1].kind, DialogueBlockKind::ToolCallInput);

    assert_eq!(turns[1].history_blocks.len(), 2);
    assert_eq!(turns[1].input_blocks.len(), 1);
    assert_eq!(
        turns[1].input_blocks[0].kind,
        DialogueBlockKind::ToolResultOutput
    );
    assert_eq!(turns[1].input_blocks[0].duration_ms, Some(174));
    assert!(turns[1].input_blocks[0].is_json);
}

#[test]
fn search_indexes_cjk_and_ascii_case_insensitively_across_turns() {
    let trace = sample_trace();
    let turns = build_rendered_trace_turns(&trace);

    let idx_git = search_call_trace(&turns, "GIT");
    assert!(idx_git.total_hits() >= 2);
    assert!(idx_git.hits_for_item("call-1") >= 2);

    let idx_zh = search_call_trace(&turns, "干净");
    assert!(idx_zh.total_hits() >= 2);
    assert_eq!(idx_zh.hits_for_item("call-1"), 1);
    assert!(idx_zh.hits_for_item("call-2") >= 1);

    let segs = split_highlight_segments("当前仓库干净，很干净", "干净", Some(1));
    assert!(segs.iter().any(|(_, k)| *k == HighlightSegmentKind::Match));
    assert!(
        segs.iter()
            .any(|(_, k)| *k == HighlightSegmentKind::ActiveMatch)
    );
}

#[test]
fn extract_dialogue_blocks_handles_qioqio_and_anthropic_json() {
    let now = Utc::now();
    let qioqio_raw = json!({
        "request": {
            "static_system_prefix": "Be concise",
            "messages": [{"role": "user", "content": "Hi"}]
        },
        "response": {
            "reasoning_content": "Thinking...",
            "content": "Hello!",
            "tool_calls": [{"call_id": "c1", "name": "read", "arguments": {"path": "a.rs"}}]
        }
    })
    .to_string();
    let blocks = extract_dialogue_blocks_from_json("raw", &qioqio_raw, now).expect("parsed");
    assert_eq!(blocks.len(), 5);
    assert_eq!(blocks[0].kind, DialogueBlockKind::SystemPrefix);
    assert_eq!(blocks[1].kind, DialogueBlockKind::UserInput);
    assert_eq!(blocks[2].kind, DialogueBlockKind::Thinking);
    assert_eq!(blocks[3].kind, DialogueBlockKind::AssistantReply);
    assert_eq!(blocks[4].kind, DialogueBlockKind::ToolCallInput);

    let anthropic_raw = json!({
        "messages": [
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "Plan steps"},
                {"type": "tool_use", "id": "tu_1", "name": "Bash", "input": {"command": "ls"}}
            ]}
        ]
    })
    .to_string();
    let a_blocks = extract_dialogue_blocks_from_json("anth", &anthropic_raw, now).expect("parsed");
    assert_eq!(a_blocks.len(), 2);
    assert_eq!(a_blocks[0].kind, DialogueBlockKind::Thinking);
    assert_eq!(a_blocks[1].kind, DialogueBlockKind::ToolCallInput);
}

#[test]
fn formatters_produce_expected_comma_numbers_and_compact_durations() {
    assert_eq!(format_comma_u64(0), "0");
    assert_eq!(format_comma_u64(999), "999");
    assert_eq!(format_comma_u64(53_036), "53,036");
    assert_eq!(format_comma_u64(1_688_042), "1,688,042");

    assert_eq!(format_duration_compact(420), "420ms");
    assert_eq!(format_duration_compact(5_800), "5.80s");
    assert_eq!(format_duration_compact(17_400), "17.4s");
    assert_eq!(format_duration_compact(72_000), "1m 12s");
}
