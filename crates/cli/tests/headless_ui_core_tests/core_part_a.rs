use crate::*;

// ----------------------------------------------------------------------
// Test 1: paste folding + lossless restore (ComposerCore + controller pool)
// ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paste_capsule_folds_and_restores_losslessly() {
    // --- Part A: pure ComposerCore folding ---
    let mut composer = ComposerCore::new();
    let raw_50 = (0..50).map(|i| format!("let x{i} = {i}; // line {i}")).collect::<Vec<_>>().join("\n");
    let label = composer.insert_paste(&raw_50).expect("50-line paste must fold");
    assert_eq!(label, "[Pasted text #1 · 50 lines]");
    assert_eq!(composer.text(), label, "buffer holds only the compact capsule");
    let expanded = composer.expand_for_submit().expect("submit expands capsules");
    assert_eq!(expanded, raw_50, "submit restores the payload 100% losslessly");
    assert_eq!(composer.history_len(), 1);

    // --- Part B: controller-side pool expansion over the protocol ---
    let ws = TempDir::new("paste_ctrl");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "Noted.",
                    "tool_calls": [],
                    "usage": {"input_tokens": 40, "output_tokens": 6, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "stop"
                }}
            ]
        }),
    );
    let (ctrl, event_rx, hitl_rx) = spawn_session(&ws, &mock).await;
    let (frontend, recorder) = MockFrontend::with_script(
        vec![
            UiAction::RegisterPaste { label: label.clone(), raw_text: raw_50.clone() },
            UiAction::SubmitInput { raw_text: format!("summarize {label}") },
        ],
        vec![UiAction::Quit],
    );
    run_headless_session(&ctrl, event_rx, hitl_rx, Box::new(frontend))
        .await
        .expect("headless session runs");

    let events = recorder.events_snapshot();
    let SemanticBlock::UserPromptBlock { display_text, pasted_summaries } =
        block_of(&events, |b| matches!(b, SemanticBlock::UserPromptBlock { .. }))
    else {
        unreachable!()
    };
    assert_eq!(display_text, format!("summarize {label}"));
    assert!(pasted_summaries.contains(&label), "capsule listed in pasted_summaries");

    // Downstream the controller expanded the capsule: the event log's real
    // user input equals the full 50-line payload.
    let user_inputs: Vec<String> = ctrl
        .event_log()
        .all_events()
        .await
        .expect("read event log")
        .into_iter()
        .filter_map(|env| match env.payload {
            qioqio_core::EventPayload::UserInput { content, .. } => Some(content),
            _ => None,
        })
        .collect();
    assert_eq!(user_inputs.len(), 1, "exactly one user turn");
    // The capsule label is replaced by the payload inline, preserving the
    // surrounding prompt text.
    assert_eq!(user_inputs[0], format!("summarize {raw_50}"), "downstream message restores the full paste");
}

// ----------------------------------------------------------------------
// Test 2: `/` slash + `@` file completion state machine
// ----------------------------------------------------------------------

struct FixedFiles(Vec<String>);

impl FileCompleter for FixedFiles {
    fn list_relative_files(&self) -> Vec<String> {
        self.0.clone()
    }
}

#[test]
fn slash_and_at_completions_drive_popup_model() {
    let files = Arc::new(FixedFiles(vec![
        "Cargo.toml".to_owned(),
        "crates/cli/src/main.rs".to_owned(),
        "src/ui_core/mod.rs".to_owned(),
    ]));
    let mut composer = ComposerCore::new().with_file_completer(files.clone());

    // Slash completion: `/mo` matches /model and /mouse.
    for ch in "/mo".chars() {
        composer.insert_char(ch);
    }
    let popup = composer.popup().expect("slash popup open");
    assert_eq!(popup.kind, PopupKind::Slash);
    assert!(popup.items.iter().any(|i| i.title == "/model"));
    assert!(popup.items.iter().any(|i| i.title == "/mouse"));
    assert!(!popup.items.iter().any(|i| i.title == "/compact"));
    // Selection cycling wraps and commit inserts the highlighted candidate.
    let start = popup.selected;
    assert!(composer.popup_next());
    assert_eq!(composer.popup().expect("still open").selected, start + 1);
    let highlighted = composer
        .popup()
        .expect("still open")
        .selected_item()
        .expect("selection points at an item")
        .title
        .clone();
    assert!(composer.popup_commit());
    assert!(
        composer.text().starts_with(&format!("{highlighted} ")),
        "commit inserts the highlighted command, got {:?}",
        composer.text()
    );

    // `@` fuzzy completion: `@Carg` matches Cargo.toml; `@main` matches src/main.rs.
    let mut composer = ComposerCore::new().with_file_completer(files);
    composer.insert_str("check @Carg");
    let popup = composer.popup().expect("file popup open");
    assert_eq!(popup.kind, PopupKind::File);
    assert_eq!(popup.items[0].title, "Cargo.toml");
    assert!(composer.popup_commit());
    assert_eq!(composer.text(), "check @Cargo.toml");

    composer.insert_str(" @main");
    let popup = composer.popup().expect("fuzzy popup open");
    assert!(popup.items.iter().any(|i| i.title == "crates/cli/src/main.rs"));

    // Hot-settings commands are present in the canonical palette catalog.
    let catalog = default_slash_popup_items(qioqio_cli::i18n::Locale::EnUs);
    for cmd in ["/model", "/effort", "/settings", "/compact", "/doctor", "/curate"] {
        assert!(catalog.iter().any(|i| i.title == cmd), "palette missing {cmd}");
    }
}

// ----------------------------------------------------------------------
// Test 3: streaming turn → structured ToolCallBlock + FileDiffBlock
// ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_turn_emits_tool_and_diff_blocks() {
    let ws = TempDir::new("stream_diff");
    let twelve_lines = (1..=12).map(|i| format!("line-{i:02}")).collect::<Vec<_>>().join("\n");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "",
                    "reasoning_content": "Writing the demo notes file.",
                    "tool_calls": [
                        { "call_id": "w1", "name": "write",
                          "arguments": {"path": "notes/demo.txt", "content": "alpha\nbeta\ngamma\n"} }
                    ],
                    "usage": {"input_tokens": 120, "output_tokens": 30, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 5},
                    "finish_reason": "tool_calls"
                }},
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "",
                    "tool_calls": [
                        { "call_id": "w2", "name": "write",
                          "arguments": {"path": "notes/big.txt", "content": twelve_lines } },
                        { "call_id": "r1", "name": "read",
                          "arguments": {"path": "notes/big.txt"} }
                    ],
                    "usage": {"input_tokens": 150, "output_tokens": 20, "cached_tokens": 60, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "tool_calls"
                }},
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "Demo notes written.",
                    "tool_calls": [],
                    "usage": {"input_tokens": 180, "output_tokens": 12, "cached_tokens": 90, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "stop"
                }}
            ]
        }),
    );
    let (ctrl, event_rx, hitl_rx) = spawn_session(&ws, &mock).await;
    let (frontend, recorder) = MockFrontend::with_script(
        vec![UiAction::SubmitInput { raw_text: "write the demo notes file".to_owned() }],
        vec![UiAction::Quit],
    );
    run_headless_session(&ctrl, event_rx, hitl_rx, Box::new(frontend))
        .await
        .expect("headless streaming turn");

    let events = recorder.events_snapshot();

    // Streaming increment precedes the finalized card.
    let stream_idx = events.iter().position(|ev| {
        matches!(
            ev,
            UiEvent::StreamingDelta(StreamingDelta::ToolCallProgress { call_id, tool_name, .. })
                if call_id == "w1" && tool_name == "write"
        )
    }).expect("ToolCallProgress streaming delta emitted");
    let card_idx = events.iter().position(|ev| {
        matches!(ev, UiEvent::CommitBlock(SemanticBlock::ToolCallBlock { call_id, .. }) if call_id == "w1")
    }).expect("ToolCallBlock committed");
    let diff_idx = events.iter().position(|ev| {
        matches!(ev, UiEvent::CommitBlock(SemanticBlock::FileDiffBlock { file_path, .. }) if file_path == "notes/demo.txt")
    }).expect("FileDiffBlock committed");
    let markdown_idx = events.iter().position(|ev| {
        matches!(ev, UiEvent::CommitBlock(SemanticBlock::AssistantMarkdownBlock { markdown_raw })
            if markdown_raw.contains("Demo notes written"))
    }).expect("assistant markdown committed");
    assert!(stream_idx < card_idx, "streaming delta precedes the card");
    assert!(card_idx < diff_idx, "tool card precedes its diff");
    assert!(diff_idx < markdown_idx, "diff precedes the final reply");

    // The write tool really executed against the workspace.
    assert!(ws.path().join("notes/demo.txt").is_file(), "write tool executed");

    // Structured diff model: 3 additions, 0 deletions, one full-write hunk.
    let UiEvent::CommitBlock(SemanticBlock::FileDiffBlock { additions, deletions, hunks, .. }) =
        &events[diff_idx]
    else {
        unreachable!()
    };
    assert_eq!(*additions, 3);
    assert_eq!(*deletions, 0);
    assert_eq!(hunks.len(), 1);
    assert_eq!(hunks[0].lines.len(), 3);

    // Tool card status + elapsed timing.
    let UiEvent::CommitBlock(SemanticBlock::ToolCallBlock { tool_name, status, elapsed_ms, is_error, .. }) =
        &events[card_idx]
    else {
        unreachable!()
    };
    assert_eq!(tool_name, "write");
    assert!(!*is_error);
    assert_eq!(format!("{status:?}"), "Success");
    assert!(elapsed_ms.is_some());

    // Long tool output folds in the logic layer: the 12-line read keeps an
    // 8-line preview (MAX_PREVIEW_LINES) with the rest counted as hidden.
    let read_idx = events.iter().position(|ev| {
        matches!(
            ev,
            UiEvent::CommitBlock(SemanticBlock::ToolCallBlock { call_id, tool_name, .. })
                if call_id == "r1" && tool_name == "read"
        )
    }).expect("read ToolCallBlock committed");
    let UiEvent::CommitBlock(SemanticBlock::ToolCallBlock {
        preview_lines, hidden_line_count, ..
    }) = &events[read_idx]
    else {
        unreachable!()
    };
    assert_eq!(preview_lines.len(), 8, "preview clamps to MAX_PREVIEW_LINES");
    assert_eq!(*hidden_line_count, 4, "12 lines - 8 preview = 4 hidden");
    assert!(preview_lines[0].contains("line-01"));

    // Phase progression observed RunningTool and terminated Idle.
    assert!(events.iter().any(|ev| matches!(ev, UiEvent::TurnPhase(TurnPhase::RunningTool))));
    assert!(events.iter().any(|ev| matches!(ev, UiEvent::TurnPhase(TurnPhase::Idle))));
    assert!(events.iter().any(|ev| matches!(ev, UiEvent::Shutdown)));
}

// ----------------------------------------------------------------------
// Test 4: slash hot-switch + tiered approval round-trip
// ----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slash_hot_switch_and_tiered_approval_round_trip() {
    let ws = TempDir::new("hitl");
    std::fs::create_dir_all(ws.path().join("tmpdir_a")).expect("create tmpdir_a");
    std::fs::create_dir_all(ws.path().join("tmpdir_b")).expect("create tmpdir_b");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "",
                    "tool_calls": [
                        { "call_id": "gc0", "name": "bash_pty", "arguments": {"command": "git clean -fX ./tmpdir_std"} }
                    ],
                    "usage": {"input_tokens": 60, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "tool_calls"
                }},
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "Standard-tier cleanup done.",
                    "tool_calls": [],
                    "usage": {"input_tokens": 90, "output_tokens": 8, "cached_tokens": 30, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "stop"
                }},
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "",
                    "tool_calls": [
                        { "call_id": "rm1", "name": "bash_pty", "arguments": {"command": "rm -rf ./tmpdir_a"} }
                    ],
                    "usage": {"input_tokens": 90, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "tool_calls"
                }},
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "First removal done.",
                    "tool_calls": [],
                    "usage": {"input_tokens": 130, "output_tokens": 10, "cached_tokens": 60, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "stop"
                }},
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "",
                    "tool_calls": [
                        { "call_id": "rm2", "name": "bash_pty", "arguments": {"command": "rm -rf ./tmpdir_b"} }
                    ],
                    "usage": {"input_tokens": 170, "output_tokens": 20, "cached_tokens": 100, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "tool_calls"
                }},
                { "role": "worker", "action": "response", "response": {
                    "model": "mock-model", "content": "Second removal done.",
                    "tool_calls": [],
                    "usage": {"input_tokens": 210, "output_tokens": 10, "cached_tokens": 140, "cache_creation_tokens": 0, "reasoning_tokens": 0},
                    "finish_reason": "stop"
                }}
            ]
        }),
    );
    let (ctrl, event_rx, hitl_rx) = spawn_session(&ws, &mock).await;
    let session = UiController::spawn(ctrl.clone(), event_rx, hitl_rx)
        .await
        .expect("spawn bridge");
    let mut snapshot_rx = session.snapshot_rx;
    let mut event_rx = session.event_rx;
    let action_tx = &session.action_tx;

    // --- Turn 0: Standard-tier approval (m10 guards `git clean`, but the UI
    // classifier keeps it Standard: default-focus allow), resolved AllowOnce ---
    action_tx
        .send(UiAction::SubmitInput { raw_text: "clean tmpdir_std".to_owned() })
        .expect("send turn 0");
    loop {
        let ev = wait_for_event(&mut event_rx, |ev| {
            matches!(
                ev,
                UiEvent::ApprovalRequested(_)
                    | UiEvent::AskUser(_)
                    | UiEvent::TurnPhase(TurnPhase::Idle)
            )
        })
        .await;
        match ev {
            UiEvent::ApprovalRequested(ApprovalPrompt { id, tier, tool_name, .. }) => {
                assert_eq!(tool_name, "bash_pty");
                assert_eq!(tier, ApprovalTier::Standard, "git clean classifies Standard");
                action_tx
                    .send(UiAction::ResolveApproval { id, decision: ApprovalDecision::AllowOnce })
                    .expect("resolve standard approval");
            }
            UiEvent::AskUser(AskUserPrompt { id, options, default_option, .. }) => {
                let answer = if options.iter().any(|o| o == "yes") {
                    "yes".to_owned()
                } else {
                    default_option.clone().or_else(|| options.first().cloned()).unwrap_or_else(|| "yes".to_owned())
                };
                action_tx.send(UiAction::ResolveAskUser { id, answer }).expect("resolve ask_user");
            }
            UiEvent::TurnPhase(TurnPhase::Idle) => break,
            _ => unreachable!(),
        }
    }

    // --- Turn 1: HighRisk approval, resolved with AllowSession ---
    action_tx
        .send(UiAction::SubmitInput { raw_text: "remove tmpdir_a".to_owned() })
        .expect("send turn 1");
    let mut approval_events = 0;
    loop {
        let ev = wait_for_event(&mut event_rx, |ev| {
            matches!(
                ev,
                UiEvent::ApprovalRequested(_)
                    | UiEvent::AskUser(_)
                    | UiEvent::TurnPhase(TurnPhase::Idle)
            )
        })
        .await;
        match ev {
            UiEvent::ApprovalRequested(ApprovalPrompt { id, tier, target, tool_name, .. }) => {
                approval_events += 1;
                assert_eq!(tool_name, "bash_pty");
                assert_eq!(tier, ApprovalTier::HighRisk, "rm -rf must classify HighRisk");
                assert!(target.contains("rm -rf"), "target summarizes the command");
                // Snapshot mirrors the pending approval.
                let snap = snapshot_rx.borrow().clone();
                assert!(snap.active_approval.is_some());
                assert_eq!(snap.turn_phase, TurnPhase::WaitingApproval);
                action_tx
                    .send(UiAction::ResolveApproval { id, decision: ApprovalDecision::AllowSession })
                    .expect("resolve approval");
            }
            UiEvent::AskUser(AskUserPrompt { id, options, default_option, .. }) => {
                // Some harness layers ask a free-form confirm first; answer it.
                let answer = if options.iter().any(|o| o == "yes") {
                    "yes".to_owned()
                } else {
                    default_option.clone().or_else(|| options.first().cloned()).unwrap_or_else(|| "yes".to_owned())
                };
                action_tx.send(UiAction::ResolveAskUser { id, answer }).expect("resolve ask_user");
            }
            UiEvent::TurnPhase(TurnPhase::Idle) => break,
            _ => unreachable!(),
        }
    }
    assert_eq!(approval_events, 1, "exactly one prompted approval in turn 1");
    assert!(!ws.path().join("tmpdir_a").exists(), "approved rm executed");

    // --- Turn 2: same tool is auto-approved under the session scope ---
    action_tx
        .send(UiAction::SubmitInput { raw_text: "remove tmpdir_b".to_owned() })
        .expect("send turn 2");
    let turn2 = collect_until_idle(&mut event_rx).await;
    assert!(
        !turn2.iter().any(|ev| matches!(ev, UiEvent::ApprovalRequested(_) | UiEvent::AskUser(_))),
        "AllowSession must auto-approve identical follow-ups"
    );
    assert!(!ws.path().join("tmpdir_b").exists(), "session-allowed rm executed");

    // --- Slash palette hot-switch updates the snapshot ---
    action_tx
        .send(UiAction::ExecuteCommandPalette {
            command_id: "/effort".to_owned(),
            args: Some("high".to_owned()),
        })
        .expect("send /effort");
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        if snapshot_rx.borrow().reasoning_effort.as_deref() == Some("high") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for reasoning_effort hot-switch"
        );
        tokio::time::timeout(TIMEOUT, snapshot_rx.changed())
            .await
            .expect("snapshot stream closed")
            .expect("snapshot changed");
    }
    // Snapshot carries the session identity surfaced by metrics.
    let snap = snapshot_rx.borrow().clone();
    assert_eq!(snap.model_id, "mock-model");
    // `Guard` is also the default — assert the *bridged* field instead: the
    // backend label is None until a SandboxStatusChanged event arrives.
    assert_eq!(snap.sandbox_badge, qioqio_cli::ui_core::SandboxBadge::Guard);
    assert!(snap.sandbox_backend.is_some(), "sandbox status was bridged, not defaulted");

    // --- Clean quit closes the loop with Shutdown ---
    action_tx.send(UiAction::Quit).expect("send quit");
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        let ev = tokio::time::timeout(TIMEOUT, event_rx.recv())
            .await
            .expect("timed out waiting for shutdown")
            .expect("channel open until shutdown");
        if matches!(ev, UiEvent::Shutdown) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "shutdown never arrived");
    }
    let snap = snapshot_rx.borrow().clone();
    assert!(snap.active_approval.is_none());
    assert_eq!(snap.turn_phase, TurnPhase::Idle);
}

// ----------------------------------------------------------------------
// Test 4b: CancelActiveTurn fail-closes a pending approval instead of
// dead-locking the turn inside the approval await.
// ----------------------------------------------------------------------

