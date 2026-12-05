//! Headless UI protocol tests (`ui_core`): no TTY required.
//!
//! A `MockFrontend` (or raw protocol channels) drives a real
//! `InteractiveSessionController` through `UiController`, asserting the
//! `UiAction` / `UiEvent` / `UiViewSnapshot` contracts offline.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use qioqio_cli::interactive::controller::{
    ControllerConfig, ControllerEvent, ControllerSpawnOptions, InteractiveSessionController,
    RunUiState,
};
use qioqio_cli::interactive::history::event_to_transcript_entry;
use qioqio_cli::interactive::hitl::HitlUiRequest;
use qioqio_cli::ui_core::{
    ApprovalDecision, ApprovalTier, AskUserPrompt, ApprovalPrompt, ComposerCore, FileCompleter,
    MockFrontend, NoticeLevel, PopupKind, SemanticBlock, StreamingDelta, TurnPhase, UiAction,
    UiController, UiControllerSession, UiEvent, default_slash_popup_items, run_headless_session,
};
use qioqio_core::{
    AgentId, EventEnvelope, EventId, EventPayload, ExecutorKind, FinishReason, LlmStreamChunk,
    ModelStreamUpdate, ToolCallId, ToolCallSpec, ToolOutput,
};
use qioqio_profiles::{CliOverrides, ProfileConfig, UserAuxConfig};
use serde_json::json;
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(60);

// ----------------------------------------------------------------------
// Local harness
// ----------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_headless_ui_{prefix}_{}_{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn load_test_profile() -> ProfileConfig {
    let profiles_dir = qioqio_cli::wiring::resolve_profiles_dir(None);
    let overlays = [PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml")];
    qioqio_cli::wiring::load_effective_profile(
        &profiles_dir,
        None,
        Some("software-dev"),
        &overlays,
        Some(&CliOverrides::default()),
    )
    .expect("load software-dev test profile")
}

fn write_mock_script(dir: &Path, name: &str, body: serde_json::Value) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, serde_json::to_string_pretty(&body).expect("serialize mock"))
        .expect("write mock script");
    path
}

async fn spawn_session(
    ws: &TempDir,
    mock: &Path,
) -> (
    InteractiveSessionController,
    mpsc::UnboundedReceiver<ControllerEvent>,
    mpsc::Receiver<HitlUiRequest>,
) {
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile: load_test_profile(),
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess")),
            resume: None,
            initial_prompt: None,
            mock_script: Some(mock.to_path_buf()),
            run_stop_without_writes: true,
            locale: qioqio_cli::i18n::Locale::EnUs,
            qioqio_home: Some(ws.path().join("home")),
        },
        ControllerSpawnOptions {
            user_aux: Some(UserAuxConfig::default()),
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn headless session");
    (ctrl, event_rx, hitl_rx)
}

/// Drains protocol events until the first `TurnPhase(Idle)` that follows a
/// non-idle phase.
async fn collect_until_idle(
    event_rx: &mut mpsc::UnboundedReceiver<UiEvent>,
) -> Vec<UiEvent> {
    let mut events = Vec::new();
    let mut seen_active = false;
    loop {
        let ev = tokio::time::timeout(TIMEOUT, event_rx.recv())
            .await
            .expect("timed out waiting for idle turn")
            .expect("ui event channel closed unexpectedly");
        let is_idle = matches!(&ev, UiEvent::TurnPhase(TurnPhase::Idle));
        seen_active |= matches!(&ev, UiEvent::TurnPhase(p) if !matches!(p, TurnPhase::Idle));
        events.push(ev);
        if is_idle && seen_active {
            return events;
        }
    }
}

/// Waits for the first event matching `pred`, discarding non-matching ones.
async fn wait_for_event(
    event_rx: &mut mpsc::UnboundedReceiver<UiEvent>,
    pred: impl Fn(&UiEvent) -> bool,
) -> UiEvent {
    loop {
        let ev = tokio::time::timeout(TIMEOUT, event_rx.recv())
            .await
            .expect("timed out waiting for protocol event")
            .expect("ui event channel closed unexpectedly");
        if pred(&ev) {
            return ev;
        }
    }
}

fn block_of(events: &[UiEvent], pred: impl Fn(&SemanticBlock) -> bool) -> SemanticBlock {
    events
        .iter()
        .find_map(|ev| match ev {
            UiEvent::CommitBlock(block) if pred(block) => Some(block.clone()),
            _ => None,
        })
        .expect("expected matching CommitBlock event")
}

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
