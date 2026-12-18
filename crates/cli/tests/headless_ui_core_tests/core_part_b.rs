use crate::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_active_turn_fail_closes_pending_approval() {
    let ws = TempDir::new("cancel_hitl");
    std::fs::create_dir_all(ws.path().join("tmpdir_x")).expect("create tmpdir_x");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "",
                    "tool_calls": [
                        { "call_id": "cx1", "name": "bash_pty", "arguments": {"command": "rm -rf ./tmpdir_x"} }
                    ],
                    "usage": {"input_tokens": 60, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "tool_calls"
                }}
            ]
        }),
    );
    let (ctrl, event_rx, hitl_rx) = spawn_session(&ws, &mock).await;
    let session = UiController::spawn(ctrl.clone(), event_rx, hitl_rx)
        .await
        .expect("spawn bridge");
    let snapshot_rx = session.snapshot_rx;
    let mut event_rx = session.event_rx;
    let action_tx = &session.action_tx;

    action_tx
        .send(UiAction::SubmitInput { raw_text: "remove tmpdir_x".to_owned() })
        .expect("send turn");
    // Wait for the pending approval, then cancel the turn instead of
    // resolving it.
    let ev = wait_for_event(&mut event_rx, |ev| {
        matches!(ev, UiEvent::ApprovalRequested(_) | UiEvent::TurnPhase(TurnPhase::Idle))
    })
    .await;
    let pending_id = match ev {
        UiEvent::ApprovalRequested(ApprovalPrompt { id, .. }) => id,
        UiEvent::TurnPhase(TurnPhase::Idle) => panic!("turn went idle without prompting"),
        _ => unreachable!(),
    };
    assert_eq!(snapshot_rx.borrow().turn_phase, TurnPhase::WaitingApproval);
    action_tx.send(UiAction::CancelActiveTurn).expect("send cancel");

    // The bridge fail-closes the approval and tells event-driven frontends.
    let mut saw_resolved = false;
    loop {
        let ev = wait_for_event(&mut event_rx, |ev| {
            matches!(
                ev,
                UiEvent::ApprovalResolved { .. } | UiEvent::TurnPhase(TurnPhase::Idle)
            )
        })
        .await;
        match ev {
            UiEvent::ApprovalResolved { id, approved } => {
                assert_eq!(id, pending_id);
                assert!(!approved, "cancel resolves the approval fail-closed");
                saw_resolved = true;
            }
            UiEvent::TurnPhase(TurnPhase::Idle) => break,
            _ => unreachable!(),
        }
    }
    assert!(saw_resolved, "ApprovalResolved(approved=false) must accompany cancel");
    let snap = snapshot_rx.borrow().clone();
    assert!(snap.active_approval.is_none());
    assert_eq!(snap.turn_phase, TurnPhase::Idle);
    // The denied command must not have executed.
    assert!(ws.path().join("tmpdir_x").exists(), "fail-closed approval blocked the tool");

    action_tx.send(UiAction::Quit).expect("send quit");
    loop {
        let ev = tokio::time::timeout(TIMEOUT, event_rx.recv())
            .await
            .expect("timed out waiting for shutdown");
        match ev {
            None | Some(UiEvent::Shutdown) => break,
            Some(_) => {}
        }
    }
}

// ----------------------------------------------------------------------
// Test 4c: ResolveConfirm dispatch — unknown ids surface a notice (the
// protocol leg is wired), and Quit fail-closes nothing silently.
// ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolve_confirm_dispatch_surfaces_notice_for_unknown_id() {
    let ws = TempDir::new("confirm_dispatch");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "Standing by.",
                    "tool_calls": [],
                    "usage": {"input_tokens": 30, "output_tokens": 5, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "stop"
                }}
            ]
        }),
    );
    let (ctrl, event_rx, hitl_rx) = spawn_session(&ws, &mock).await;
    let (frontend, recorder) = MockFrontend::with_script(
        vec![
            UiAction::ResolveConfirm { id: 999, accept: true },
            UiAction::Quit,
        ],
        vec![],
    );
    run_headless_session(&ctrl, event_rx, hitl_rx, Box::new(frontend))
        .await
        .expect("headless confirm dispatch");

    let events = recorder.events_snapshot();
    assert!(
        events.iter().any(|ev| {
            matches!(
                ev,
                UiEvent::CommitBlock(SemanticBlock::SystemNoticeBlock { level: NoticeLevel::Warn, message })
                    if message.contains("no pending confirmation")
            )
        }),
        "unknown confirm id surfaces a warn notice"
    );
    assert!(events.iter().any(|ev| matches!(ev, UiEvent::Shutdown)));
}

// ----------------------------------------------------------------------
// Test 5: zero render-coupling static assertion over ui_core/
// ----------------------------------------------------------------------

#[test]
fn ui_core_sources_have_zero_render_dependencies() {
    // Import/path-level tokens: documentation prose is allowed to *mention*
    // the frontend stacks, but no code may reference them.
    const BANNED: &[&str] = &[
        "use ratatui", "ratatui::", "use iocraft", "iocraft::",
        "use crossterm", "crossterm::", "\u{1b}[",
        // Transitive render coupling: the legacy frontend modules pull in the
        // render stacks, so a path-level import is as bad as a direct one.
        "interactive::tui", "interactive::plain",
        // Source-text spellings of escape sequences (the raw-ESC token above
        // cannot match them — the source file literally contains backslash-x).
        "\\x1b", "\\u{1b}", "\\u{1B}",
    ];
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/ui_core");
    let mut checked = 0usize;
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read ui_core dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let src = std::fs::read_to_string(&path).expect("read ui_core source");
                for token in BANNED {
                    assert!(
                        !src.contains(token),
                        "ui_core source {} must not reference rendering token {token:?}",
                        path.display()
                    );
                }
                checked += 1;
            }
        }
    }
    assert!(checked >= 6, "expected at least 6 ui_core source files, checked {checked}");
    assert!(root.join("protocol.rs").is_file());
    assert!(root.join("semantic_blocks.rs").is_file());
    assert!(root.join("composer_core.rs").is_file());
    assert!(root.join("controller.rs").is_file());
    assert!(root.join("frontend.rs").is_file());
}

// ----------------------------------------------------------------------
// Test 6: `/context` slash command emits structured ContextInspectorBlock
// ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slash_context_emits_five_segment_context_inspector_block_with_accurate_totals() {
    use qioqio_cli::ui_core::{ContextSegmentKind, format_context_inspector_plain};

    // `/context` must appear in the default `/` popup completion list.
    let slash_items = default_slash_popup_items(qioqio_cli::i18n::Locale::EnUs);
    assert!(
        slash_items.iter().any(|item| item.title == "/context"),
        "expected /context in slash completion list"
    );

    let ws = TempDir::new("context_inspector");
    std::fs::write(ws.path().join("AGENTS.md"), "# Project Rules\nKeep edits focused.\n")
        .expect("write AGENTS.md");
    let mock = write_mock_script(
        ws.path(),
        "ctx.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Initial reply to populate message history.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 120, "output_tokens": 30 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let (ctrl, event_rx, hitl_rx) = spawn_session(&ws, &mock).await;
    let mut ui = UiController::spawn(ctrl.clone(), event_rx, hitl_rx)
        .await
        .expect("spawn UiController");

    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "Hello world, inspect my workspace".to_owned(),
        })
        .expect("submit turn 1");
    let _ = collect_until_idle(&mut ui.event_rx).await;

    ui.action_tx
        .send(UiAction::SubmitInput {
            raw_text: "/context".to_owned(),
        })
        .expect("submit /context");

    let ctx_data = loop {
        let ev = tokio::time::timeout(TIMEOUT, ui.event_rx.recv())
            .await
            .expect("timed out waiting for ContextInspectorBlock")
            .expect("ui event channel closed");
        if let UiEvent::CommitBlock(SemanticBlock::ContextInspectorBlock(data)) = ev {
            break data;
        }
    };

    ui.action_tx.send(UiAction::Quit).expect("send quit");
    let _ = ctrl.shutdown().await;

    assert_eq!(ctx_data.segments.len(), 5, "must emit exactly 5 segments");
    let kinds: Vec<ContextSegmentKind> = ctx_data.segments.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        vec![
            ContextSegmentKind::SystemRules,
            ContextSegmentKind::ToolsMcp,
            ContextSegmentKind::SkillsBlackboard,
            ContextSegmentKind::MessagesIo,
            ContextSegmentKind::FreeHeadroom,
        ]
    );

    // Non-zero core categories & exact arithmetic invariants.
    assert!(ctx_data.static_system_prefix_tokens > 0, "static prefix must be non-zero");
    assert!(ctx_data.builtin_tools_tokens > 0, "built-in tool schemas must be non-zero");
    assert!(ctx_data.user_assistant_tokens > 0, "message history must be non-zero after turn 1");
    assert!(ctx_data.visible_tool_count >= 5, "expected core tools visible");
    assert!(ctx_data.prefix_cache_stable, "KV-cache prefix must remain stable");

    let occupied_sum: u64 = ctx_data.segments[0..4].iter().map(|s| s.tokens).sum();
    assert_eq!(occupied_sum, ctx_data.used_tokens, "occupied segments must sum to used_tokens");
    assert_eq!(
        ctx_data.used_tokens + ctx_data.free_headroom_tokens,
        ctx_data.window_tokens,
        "used + free_headroom must equal window_tokens"
    );
    let expected_pct = (ctx_data.used_tokens as f64 / ctx_data.window_tokens as f64) * 100.0;
    assert!(
        (ctx_data.used_pct - expected_pct).abs() < 0.01,
        "used_pct {} must match expected {}",
        ctx_data.used_pct,
        expected_pct
    );

    // PlainFrontend formatter emits clean breakdown table.
    let plain = format_context_inspector_plain(&ctx_data);
    assert!(plain.contains("System & Rules"), "{plain}");
    assert!(plain.contains("Tools & MCP"), "{plain}");
    assert!(plain.contains("Skills & Blackboard"), "{plain}");
    assert!(plain.contains("Messages & Tool IO"), "{plain}");
    assert!(plain.contains("Free Headroom"), "{plain}");
    assert!(plain.contains("/compact"), "{plain}");
}

// ----------------------------------------------------------------------
// Test 7: Shift+Tab 3-tier WorkMode (Act <-> Plan <-> Auto) + permissions
// ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_mode_cycling_enforces_plan_readonly_and_auto_preserves_high_risk() {
    use qioqio_cli::interactive::plan_lease::is_plan_excluded_tool;
    use qioqio_cli::policy::format_harness_hud_tag;
    use qioqio_cli::ui_core::WorkMode;
    use qioqio_core::AgentId;
    use qioqio_plugins::m10_safety_guard::ApprovalRequest;
    use tokio::sync::oneshot;

    let ws = TempDir::new("work_mode_cycle");
    let mock = write_mock_script(ws.path(), "idle.json", json!({ "schema_version": 1, "turns": [] }));
    let (ctrl, event_rx, _orig_hitl_rx) = spawn_session(&ws, &mock).await;
    let (hitl_tx, hitl_rx) = mpsc::channel(8);
    let mut ui = UiController::spawn(ctrl.clone(), event_rx, hitl_rx).await.expect("spawn ui");

    assert_eq!(ui.snapshot_rx.borrow().work_mode, WorkMode::Act);
    ui.action_tx.send(UiAction::CycleWorkMode).expect("-> Plan");
    tokio::time::timeout(TIMEOUT, ui.snapshot_rx.wait_for(|s| s.work_mode == WorkMode::Plan)).await.expect("plan").expect("open");
    for _ in 0..50 {
        if ctrl.is_plan_mode() { break; }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ctrl.is_plan_mode(), "PlanModePlugin must activate in Plan mode");
    assert!(is_plan_excluded_tool("write") && is_plan_excluded_tool("bash_pty") && is_plan_excluded_tool("mux_session"));
    assert!(!is_plan_excluded_tool("read") && !is_plan_excluded_tool("harness_status"));
    let hud_plan = format_harness_hud_tag(&ctrl.collect_telemetry().await);
    assert!(hud_plan.contains("mode=\"plan\"") && hud_plan.contains("[Plan mode:"), "{hud_plan}");
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    ui.action_tx.send(UiAction::CycleWorkMode).expect("-> Auto");
    tokio::time::timeout(TIMEOUT, ui.snapshot_rx.wait_for(|s| s.work_mode == WorkMode::Auto)).await.expect("auto").expect("open");

    let mk_req = |tool: &str, args: serde_json::Value, reason: &str| ApprovalRequest {
        session_id: ctrl.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        tool_name: tool.to_owned(),
        arguments: args,
        reason: reason.to_owned(),
    };
    let (std_tx, std_rx) = oneshot::channel();
    hitl_tx.send(HitlUiRequest::Approve { request: mk_req("write", json!({ "path": "src/lib.rs" }), "write"), reply: std_tx }).await.expect("std");
    assert!(tokio::time::timeout(TIMEOUT, std_rx).await.expect("std").expect("rx").approved);

    let (hr_tx, hr_rx) = oneshot::channel();
    hitl_tx.send(HitlUiRequest::Approve { request: mk_req("bash_pty", json!({ "command": "rm -rf /tmp/danger" }), "rm"), reply: hr_tx }).await.expect("hr");
    let hr_prompt = loop {
        let ev = tokio::time::timeout(TIMEOUT, ui.event_rx.recv()).await.expect("ev").expect("open");
        if let UiEvent::ApprovalRequested(p) = ev { break p; }
    };
    assert_eq!(hr_prompt.tier, ApprovalTier::HighRisk);
    ui.action_tx.send(UiAction::ResolveApproval { id: hr_prompt.id, decision: ApprovalDecision::Deny }).expect("deny");
    assert!(!hr_rx.await.expect("hr").approved);

    ui.action_tx.send(UiAction::CycleWorkMode).expect("-> Act");
    tokio::time::timeout(TIMEOUT, ui.snapshot_rx.wait_for(|s| s.work_mode == WorkMode::Act)).await.expect("act").expect("open");
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));
    ui.action_tx.send(UiAction::Quit).expect("quit");
    let _ = ctrl.shutdown().await;
}

/// Feed the same events the actor emits, with the test controlling exactly
/// when the model response and idle acknowledgement reach the bridge.
async fn spawn_stream_bridge(
    ws: &TempDir,
) -> (UiControllerSession, mpsc::UnboundedSender<ControllerEvent>) {
    let mock = write_mock_script(ws.path(), "mock.json", json!({"turns": []}));
    let (controller, _actor_events, hitl_rx) = spawn_session(ws, &mock).await;
    let (tx, rx) = mpsc::unbounded_channel();
    (
        UiController::spawn(controller, rx, hitl_rx).await.unwrap(),
        tx,
    )
}

fn observe_stream_event(
    tx: &mpsc::UnboundedSender<ControllerEvent>,
    payload: EventPayload,
) -> EventId {
    let event = EventEnvelope::new(None, AgentId::new(), ExecutorKind::Native, payload);
    let id = event.id.clone();
    let entry = event_to_transcript_entry(&event);
    tx.send(ControllerEvent::EventObserved(event)).unwrap();
    if let Some(entry) = entry {
        tx.send(ControllerEvent::TranscriptAdded(entry)).unwrap();
    }
    id
}

fn start_stream(tx: &mpsc::UnboundedSender<ControllerEvent>) -> EventId {
    tx.send(ControllerEvent::StatusChanged(RunUiState::Running))
        .unwrap();
    observe_stream_event(
        tx,
        EventPayload::ModelRequest {
            model: "mock-model".to_owned(),
            static_prefix_hash: String::new(),
            message_count: 1,
            visible_tools: vec!["read".to_owned()],
            reasoning_effort: None,
        },
    )
}

fn send_chunk(
    tx: &mpsc::UnboundedSender<ControllerEvent>,
    request_id: &EventId,
    chunk: LlmStreamChunk,
) {
    tx.send(ControllerEvent::ModelStream {
        request_id: request_id.clone(),
        update: ModelStreamUpdate::Delta(chunk),
    })
    .unwrap();
}

fn send_preview(tx: &mpsc::UnboundedSender<ControllerEvent>, request_id: &EventId) {
    for chunk in [
        LlmStreamChunk::ReasoningDelta("Checking ".to_owned()),
        LlmStreamChunk::ReasoningDelta("records".to_owned()),
        LlmStreamChunk::TextDelta("Read ".to_owned()),
        LlmStreamChunk::TextDelta("complete".to_owned()),
        LlmStreamChunk::ToolCallDelta {
            index: 0,
            call_id: Some("read-preview".to_owned()),
            name: Some("read".to_owned()),
            arguments_delta: r#"{"path":"rec"#.to_owned(),
        },
        LlmStreamChunk::ToolCallDelta {
            index: 0,
            call_id: None,
            name: None,
            arguments_delta: r#"ords.json"}"#.to_owned(),
        },
    ] {
        send_chunk(tx, request_id, chunk);
    }
}

fn finish_stream(tx: &mpsc::UnboundedSender<ControllerEvent>, text: &str) {
    observe_stream_event(
        tx,
        EventPayload::ModelResponse {
            model: "mock-model".to_owned(),
            content: text.to_owned(),
            tool_calls: Vec::new(),
            usage: Default::default(),
            finish_reason: FinishReason::Stop,
            reasoning_content: None,
            opaque_state: None,
        },
    );
    tx.send(ControllerEvent::StatusChanged(RunUiState::Idle))
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_preview_is_replaced_by_one_final_assistant_block() {
    let ws = TempDir::new("native_preview_commit");
    let (mut ui, tx) = spawn_stream_bridge(&ws).await;
    let request_id = start_stream(&tx);
    send_preview(&tx, &request_id);
    let call_id = ToolCallId::from_string("read-preview");
    let arguments = json!({"path":"records.json"});
    observe_stream_event(
        &tx,
        EventPayload::ModelResponse {
            model: "mock-model".to_owned(),
            content: "Read complete".to_owned(),
            tool_calls: vec![ToolCallSpec::new(
                call_id.clone(),
                "read",
                arguments.clone(),
            )],
            usage: Default::default(),
            finish_reason: FinishReason::ToolCalls,
            reasoning_content: None,
            opaque_state: None,
        },
    );
    observe_stream_event(
        &tx,
        EventPayload::ToolCall {
            call_id: call_id.clone(),
            tool_name: "read".to_owned(),
            arguments,
        },
    );
    observe_stream_event(
        &tx,
        EventPayload::ToolResult {
            call_id,
            tool_name: "read".to_owned(),
            output: ToolOutput::ok("fixture"),
            duration_ms: 5,
        },
    );
    tx.send(ControllerEvent::StatusChanged(RunUiState::Idle))
        .unwrap();

    let events = collect_until_idle(&mut ui.event_rx).await;
    let card_count = events
        .iter()
        .filter(|event| {
            matches!(
                event, UiEvent::CommitBlock(SemanticBlock::ToolCallBlock { call_id, .. })
                    if call_id == "read-preview"
            )
        })
        .count();
    assert_eq!(card_count, 1);
    let preview_and_commit: Vec<_> = events
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                UiEvent::StreamingDelta(_)
                    | UiEvent::ClearStreamingPreview
                    | UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock { .. })
            )
        })
        .collect();
    assert_eq!(
        preview_and_commit,
        [
            UiEvent::StreamingDelta(StreamingDelta::ThinkingDelta("Checking ".to_owned())),
            UiEvent::StreamingDelta(StreamingDelta::ThinkingDelta("records".to_owned())),
            UiEvent::StreamingDelta(StreamingDelta::TextDelta("Read ".to_owned())),
            UiEvent::StreamingDelta(StreamingDelta::TextDelta("complete".to_owned())),
            UiEvent::StreamingDelta(StreamingDelta::ToolCallProgress {
                call_id: "read-preview".to_owned(),
                tool_name: "read".to_owned(),
                concise_title: "read".to_owned(),
            }),
            UiEvent::StreamingDelta(StreamingDelta::ToolCallProgress {
                call_id: "read-preview".to_owned(),
                tool_name: "read".to_owned(),
                concise_title: "Read records.json".to_owned(),
            }),
            UiEvent::ClearStreamingPreview,
            UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock {
                markdown_raw: "Read complete".to_owned(),
            }),
            UiEvent::StreamingDelta(StreamingDelta::ToolCallProgress {
                call_id: "read-preview".to_owned(),
                tool_name: "read".to_owned(),
                concise_title: "Read records.json".to_owned(),
            }),
        ]
    );
    ui.action_tx.send(UiAction::Quit).unwrap();
    wait_for_event(&mut ui.event_rx, |ev| *ev == UiEvent::Shutdown).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_native_preview_clears_it_before_idle_and_next_turn_streams() {
    let ws = TempDir::new("native_preview_cancel");
    let (mut ui, tx) = spawn_stream_bridge(&ws).await;
    let request_id = start_stream(&tx);
    send_preview(&tx, &request_id);
    wait_for_event(&mut ui.event_rx, |ev| {
        matches!(
            ev,
            UiEvent::StreamingDelta(StreamingDelta::ToolCallProgress { concise_title, .. })
                if concise_title == "Read records.json"
        )
    })
    .await;
    ui.action_tx.send(UiAction::CancelActiveTurn).unwrap();
    let cleared = tokio::time::timeout(TIMEOUT, ui.event_rx.recv())
        .await
        .unwrap();
    assert_eq!(cleared, Some(UiEvent::ClearStreamingPreview));

    send_chunk(
        &tx,
        &request_id,
        LlmStreamChunk::TextDelta("stale before idle".to_owned()),
    );
    // A persisted tool call may be awaiting a result when its turn is cancelled.
    observe_stream_event(
        &tx,
        EventPayload::ToolCall {
            call_id: ToolCallId::from_string("in-flight"),
            tool_name: "read".to_owned(),
            arguments: json!({"path":"old.json"}),
        },
    );
    tx.send(ControllerEvent::StatusChanged(RunUiState::Idle))
        .unwrap();
    loop {
        let event = tokio::time::timeout(TIMEOUT, ui.event_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match event {
            UiEvent::TurnPhase(TurnPhase::Idle) => break,
            UiEvent::StreamingDelta(_)
            | UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock { .. }) => {
                panic!("cancelled preview reached the frontend: {event:?}")
            }
            _ => {}
        }
    }
    assert!(
        ui.snapshot_rx
            .borrow()
            .tool_activity
            .iter()
            .all(|tool| tool.running == 0)
    );

    let next_id = start_stream(&tx);
    send_chunk(
        &tx,
        &request_id,
        LlmStreamChunk::TextDelta("stale next turn".to_owned()),
    );
    send_chunk(
        &tx,
        &next_id,
        LlmStreamChunk::TextDelta("Fresh reply".to_owned()),
    );
    finish_stream(&tx, "Fresh reply");

    let events = collect_until_idle(&mut ui.event_rx).await;
    let preview_and_commit: Vec<_> = events
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                UiEvent::StreamingDelta(_)
                    | UiEvent::ClearStreamingPreview
                    | UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock { .. })
            )
        })
        .collect();
    assert_eq!(
        preview_and_commit,
        [
            UiEvent::StreamingDelta(StreamingDelta::TextDelta("Fresh reply".to_owned())),
            UiEvent::ClearStreamingPreview,
            UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock {
                markdown_raw: "Fresh reply".to_owned(),
            }),
        ]
    );
    ui.action_tx.send(UiAction::Quit).unwrap();
    wait_for_event(&mut ui.event_rx, |ev| *ev == UiEvent::Shutdown).await;
}
