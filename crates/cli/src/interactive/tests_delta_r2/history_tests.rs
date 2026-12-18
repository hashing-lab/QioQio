use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_slash_history_picker_cancel_and_session_switch() {
    let ws = TempDirGuard::new("r2_plain_history");
    let qhome = ws.path().join("qhome");
    let target_dir = qhome.join("sessions").join("hist_plain_target");
    seed_session_events(&target_dir, vec![
        EventPayload::UserInput { content: "Plain FTS5 target prompt".to_owned(), metadata: BTreeMap::new() },
        EventPayload::ModelResponse { model: "mock-model".to_owned(), content: "Plain target response".to_owned(), tool_calls: Vec::new(), usage: TokenUsage::default(), finish_reason: FinishReason::Stop, reasoning_content: None, opaque_state: None },
    ]).await;

    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile: load_local_test_profile(&[]),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("cur_sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome),
    })
    .await
    .expect("spawn ctrl");

    let (reader, prompts, _) = ScriptedPlainReader::new(vec![
        Ok("/history Plain".to_owned()),
        Ok("cancel".to_owned()),
        Ok("/history Plain".to_owned()),
        Ok("1".to_owned()),
        Ok("/quit".to_owned()),
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, false)
        .await
        .expect("run_plain_with_driver");

    let metrics = ctrl.metrics_snapshot();
    assert_eq!(metrics.step_count, 1);
    assert!(metrics.head_event_id.is_some());
    assert!(prompts
        .lock()
        .expect("lock prompts")
        .iter()
        .any(|p| p.contains("Select session # or ID")));
}

#[test]
fn rebuild_messages_from_lineage_preserves_reasoning_and_opaque_state() {
    use qioqio_core::{AgentId, EventEnvelope, ExecutorKind, Role, ToolCallId, ToolCallSpec, ToolOutput};
    use serde_json::json;

    let opaque = json!({
        "genai_v": 1,
        "parts": [
            {"ThoughtSignature": "sig-abc"},
            {"ReasoningContent": "Need to inspect main.rs"}
        ],
        "response_id": "msg_001"
    });
    let call = ToolCallSpec {
        call_id: ToolCallId::from_string("call_1"),
        name: "read".to_owned(),
        arguments: json!({"path": "main.rs"}),
        opaque_state: Some(json!({"thought_signatures": ["sig-abc"]})),
    };
    let lineage = vec![
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "Inspect main.rs".to_owned(),
                metadata: BTreeMap::new(),
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "glm-5.3".to_owned(),
                content: String::new(),
                reasoning_content: Some("Need to inspect main.rs".to_owned()),
                tool_calls: vec![call],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: Some(opaque.clone()),
            },
        ),
        EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("call_1"),
                tool_name: "read".to_owned(),
                output: ToolOutput::ok("fn main() {}"),
                duration_ms: 5,
            },
        ),
    ];

    let rebuilt = crate::interactive::history::rebuild_messages_from_lineage(&lineage, &[]);
    assert_eq!(rebuilt.len(), 3);
    assert_eq!(rebuilt[1].role, Role::Assistant);
    assert_eq!(
        rebuilt[1].reasoning_content.as_deref(),
        Some("Need to inspect main.rs")
    );
    assert_eq!(rebuilt[1].opaque_state, Some(opaque));
    assert_eq!(rebuilt[1].tool_calls.len(), 1);
}
