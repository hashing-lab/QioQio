use std::collections::BTreeMap;

use qioqio_core::{
    EventEnvelope, EventLog, EventPayload, ExecutorKind, JsonlTreeEventLog, TokenUsage,
};
use serde_json::json;

use crate::commands::ReplayArgs;
use super::commands::{compute_replay_stats, exec_replay, format_replay_stats_text};
use super::tests::TestTempDir;

#[tokio::test]
async fn replay_stats_computes_branch_lineage_metrics_after_rollback_and_fork() {
    use qioqio_core::{AgentId, FinishReason, ToolCallId, ToolOutput};

    let tmp = TestTempDir::new("replay_stats_lineage");
    let log_path = tmp.path().join("events.jsonl");
    let log = JsonlTreeEventLog::open(&log_path).expect("open event log");
    let agent = AgentId::from_string("worker");

    let root_id = log
        .append(EventEnvelope::new(
            None,
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "start".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .expect("append root");

    // Branch A (later orphaned by rollback + fork)
    let resp_a = log
        .append(EventEnvelope::new(
            Some(root_id.clone()),
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "branch a".to_owned(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 100,
                    output_tokens: 20,
                    cached_tokens: 40,
                    cache_creation_tokens: 10,
                    reasoning_tokens: 5,
                },
                finish_reason: FinishReason::Stop,
                reasoning_content: None,
                opaque_state: None,
            },
        ))
        .await
        .expect("append resp_a");
    let call_a = log
        .append(EventEnvelope::new(
            Some(resp_a),
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: ToolCallId::from_string("call-a"),
                tool_name: "read".to_owned(),
                arguments: json!({}),
            },
        ))
        .await
        .expect("append call_a");
    let res_a = log
        .append(EventEnvelope::new(
            Some(call_a),
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("call-a"),
                tool_name: "read".to_owned(),
                output: ToolOutput::ok("a"),
                duration_ms: 150,
            },
        ))
        .await
        .expect("append res_a");

    // Rollback to root and fork Branch B
    log.set_head(Some(root_id.clone()))
        .await
        .expect("rollback head to root");
    let resp_b = log
        .append(EventEnvelope::new(
            Some(root_id),
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "branch b".to_owned(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 200,
                    output_tokens: 50,
                    cached_tokens: 100,
                    cache_creation_tokens: 25,
                    reasoning_tokens: 10,
                },
                finish_reason: FinishReason::Stop,
                reasoning_content: None,
                opaque_state: None,
            },
        ))
        .await
        .expect("append resp_b");
    let call_b = log
        .append(EventEnvelope::new(
            Some(resp_b),
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: ToolCallId::from_string("call-b"),
                tool_name: "bash_pty".to_owned(),
                arguments: json!({}),
            },
        ))
        .await
        .expect("append call_b");
    let res_b = log
        .append(EventEnvelope::new(
            Some(call_b),
            agent,
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("call-b"),
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::ok("b"),
                duration_ms: 320,
            },
        ))
        .await
        .expect("append res_b");

    // Active head is res_b (Branch B); Branch A must be excluded.
    let val = exec_replay(ReplayArgs {
        log: log_path.clone(),
        head: None,
        stats: true,
        json: true,
    })
    .await
    .expect("exec_replay --stats");

    assert_eq!(val["head"], json!(res_b.as_str()));
    assert_eq!(val["count"], json!(4));
    let stats = &val["stats"];
    assert_eq!(stats["total_events"], json!(4));
    assert_eq!(stats["event_type_counts"]["user_input"], json!(1));
    assert_eq!(stats["event_type_counts"]["model_response"], json!(1));
    assert_eq!(stats["event_type_counts"]["tool_call"], json!(1));
    assert_eq!(stats["event_type_counts"]["tool_result"], json!(1));
    assert_eq!(stats["tool_calls"], json!(1));
    assert_eq!(stats["tool_results"], json!(1));
    assert_eq!(stats["tool_duration_ms_total"], json!(320));
    assert_eq!(stats["usage"]["input_tokens"], json!(200));
    assert_eq!(stats["usage"]["output_tokens"], json!(50));
    assert_eq!(stats["usage"]["cached_tokens"], json!(100));
    assert_eq!(stats["usage"]["cache_creation_tokens"], json!(25));
    assert_eq!(stats["usage"]["reasoning_tokens"], json!(10));
    let hit_rate = stats["cache_hit_rate"].as_f64().expect("cache_hit_rate f64");
    assert!((hit_rate - 0.5).abs() < 1e-9);

    let text = format_replay_stats_text(&val);
    assert!(text.contains("total_events: 4"));
    assert!(text.contains("duration_ms_total=320"));
    assert!(text.contains("input=200"));
    assert!(text.contains("cached=100"));
    assert!(text.contains("50.00%"));

    // Explicit --head targets Branch A cleanly.
    let val_a = exec_replay(ReplayArgs {
        log: log_path,
        head: Some(res_a.as_str().to_owned()),
        stats: true,
        json: true,
    })
    .await
    .expect("exec_replay --stats --head res_a");
    assert_eq!(val_a["stats"]["tool_duration_ms_total"], json!(150));
    assert_eq!(val_a["stats"]["usage"]["input_tokens"], json!(100));
    let hit_a = val_a["stats"]["cache_hit_rate"]
        .as_f64()
        .expect("branch a cache_hit_rate");
    assert!((hit_a - 0.4).abs() < 1e-9);
}

#[tokio::test]
async fn replay_stats_zero_input_tokens_and_preserves_default_non_stats_output() {
    use qioqio_core::{AgentId, ToolCallId, ToolOutput};

    let tmp = TestTempDir::new("replay_stats_default");
    let log_path = tmp.path().join("events.jsonl");
    let log = JsonlTreeEventLog::open(&log_path).expect("open event log");
    let agent = AgentId::from_string("worker");

    let root_id = log
        .append(EventEnvelope::new(
            None,
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "root".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .expect("append root");
    let _alt_branch = log
        .append(EventEnvelope::new(
            Some(root_id.clone()),
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "alt".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .expect("append alt");

    log.set_head(Some(root_id.clone()))
        .await
        .expect("rollback to root");
    let call_id = log
        .append(EventEnvelope::new(
            Some(root_id),
            agent.clone(),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: ToolCallId::from_string("c1"),
                tool_name: "read".to_owned(),
                arguments: json!({}),
            },
        ))
        .await
        .expect("append call");
    let res_id = log
        .append(EventEnvelope::new(
            Some(call_id),
            agent,
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("c1"),
                tool_name: "read".to_owned(),
                output: ToolOutput::ok("ok"),
                duration_ms: 42,
            },
        ))
        .await
        .expect("append result");

    // Zero input tokens -> cache_hit_rate == 0.0 (no NaN)
    let stats_val = exec_replay(ReplayArgs {
        log: log_path.clone(),
        head: None,
        stats: true,
        json: true,
    })
    .await
    .expect("exec_replay --stats");
    assert_eq!(stats_val["head"], json!(res_id.as_str()));
    assert_eq!(stats_val["stats"]["total_events"], json!(3));
    assert_eq!(stats_val["stats"]["tool_duration_ms_total"], json!(42));
    assert_eq!(stats_val["stats"]["usage"]["input_tokens"], json!(0));
    assert_eq!(stats_val["stats"]["cache_hit_rate"], json!(0.0));

    // Non-stats mode preserves exact legacy fields and full event list when --head is omitted.
    let default_val = exec_replay(ReplayArgs {
        log: log_path,
        head: None,
        stats: false,
        json: true,
    })
    .await
    .expect("exec_replay default");
    assert!(default_val.get("stats").is_none());
    assert_eq!(default_val["head"], json!(res_id.as_str()));
    assert_eq!(default_val["count"], json!(4));
    assert_eq!(
        default_val["events"].as_array().map(Vec::len),
        Some(4)
    );
}

#[test]
fn replay_stats_accumulates_final_acp_usage_stream_and_ignores_non_final() {
    use qioqio_core::AgentId;

    let agent = AgentId::from_string("acp-worker");
    let acp = ExecutorKind::Acp { adapter: "acp".to_owned() };

    let non_final_usage =
        r#"{"input_tokens":400,"output_tokens":80,"cached_tokens":20,"cache_creation_tokens":5,"reasoning_tokens":3}"#;
    let malformed_final_usage = "not-valid-usage-json";
    let final_usage =
        r#"{"input_tokens":300,"output_tokens":60,"cached_tokens":150,"cache_creation_tokens":30,"reasoning_tokens":12}"#;

    let external_output = |stream: &str, content: &str, is_final: bool| {
        EventEnvelope::new(
            None,
            agent.clone(),
            acp.clone(),
            EventPayload::ExternalAgentOutput {
                executor_id: "acp-agent".to_owned(),
                stream: stream.to_owned(),
                content: content.to_owned(),
                is_final,
            },
        )
    };

    let events = vec![
        // Non-final usage update: must be ignored.
        external_output("usage", non_final_usage, false),
        // Final output on a non-usage stream: must be ignored.
        external_output("stdout", "partial stdout", true),
        // Final usage with malformed JSON: parse error must be ignored.
        external_output("usage", malformed_final_usage, true),
        // Final usage update: must be accumulated.
        external_output("usage", final_usage, true),
    ];

    let stats = compute_replay_stats(&events);

    assert_eq!(stats["total_events"], json!(4));
    assert_eq!(stats["event_type_counts"]["external_agent_output"], json!(4));
    assert_eq!(stats["usage"]["input_tokens"], json!(300));
    assert_eq!(stats["usage"]["output_tokens"], json!(60));
    assert_eq!(stats["usage"]["cached_tokens"], json!(150));
    assert_eq!(stats["usage"]["cache_creation_tokens"], json!(30));
    assert_eq!(stats["usage"]["reasoning_tokens"], json!(12));
    let hit_rate = stats["cache_hit_rate"].as_f64().expect("cache_hit_rate f64");
    assert!((hit_rate - 0.5).abs() < 1e-9);
}

#[test]
fn replay_stats_deduplicates_acp_usage_when_verified_model_response_also_emitted() {
    use qioqio_core::{AgentId, FinishReason};

    let agent = AgentId::from_string("acp-worker");
    let acp = ExecutorKind::Acp {
        adapter: "claude-agent-acp".to_owned(),
    };
    let turn_usage = TokenUsage {
        input_tokens: 1000,
        output_tokens: 200,
        cached_tokens: 500,
        cache_creation_tokens: 0,
        reasoning_tokens: 0,
    };

    // Post-C1 verified ACP turn emits BOTH ExternalAgentOutput(usage, is_final=true)
    // AND ModelResponse with the same turn's TokenUsage — must count once, not 2x.
    let events = vec![
        EventEnvelope::new(
            None,
            agent.clone(),
            acp.clone(),
            EventPayload::ExternalAgentOutput {
                executor_id: "acp-worker".to_owned(),
                stream: "usage".to_owned(),
                content: serde_json::to_string(&turn_usage).expect("json"),
                is_final: true,
            },
        ),
        EventEnvelope::new(
            None,
            agent,
            acp,
            EventPayload::ModelResponse {
                model: "haiku".to_owned(),
                content: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: turn_usage,
                finish_reason: FinishReason::Stop,
                reasoning_content: None,
                opaque_state: None,
            },
        ),
    ];

    let stats = compute_replay_stats(&events);
    assert_eq!(stats["usage"]["input_tokens"], json!(1000));
    assert_eq!(stats["usage"]["output_tokens"], json!(200));
    assert_eq!(stats["usage"]["cached_tokens"], json!(500));
}
