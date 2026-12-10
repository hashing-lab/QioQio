use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use qioqio_core::EventPayload;
use qioqio_profiles::{CliOverrides, ProfileConfig};
use serde_json::json;
use tokio::sync::mpsc;

use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, RunUiState, TranscriptKind,
};
use crate::wiring::{load_effective_profile, resolve_profiles_dir};

pub(super) struct TempDirGuard(PathBuf);

impl TempDirGuard {
    pub(super) fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_m2_ctrl_{prefix}_{}_{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn load_local_test_profile(overlays: &[PathBuf]) -> ProfileConfig {
    let profiles_dir = resolve_profiles_dir(None);
    let mut ov = overlays.to_vec();
    let local_overlay =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml");
    if ov.is_empty() && local_overlay.is_file() {
        ov.push(local_overlay);
    }
    load_effective_profile(
        &profiles_dir,
        None,
        Some("software-dev"),
        &ov,
        Some(&CliOverrides::default()),
    )
    .expect("load software-dev test profile")
}

pub(super) fn write_mock_script(dir: &Path, name: &str, body: serde_json::Value) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&body).expect("serialize mock"),
    )
    .expect("write mock script");
    path
}

pub(super) async fn collect_until_idle(
    event_rx: &mut mpsc::UnboundedReceiver<ControllerEvent>,
    timeout_secs: u64,
) -> Vec<ControllerEvent> {
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let ev = tokio::time::timeout_at(deadline, event_rx.recv())
            .await
            .expect("timed out waiting for Idle")
            .expect("controller event channel closed unexpectedly");
        let is_idle = matches!(ev, ControllerEvent::StatusChanged(RunUiState::Idle));
        events.push(ev);
        if is_idle {
            break;
        }
    }
    events
}

async fn wait_for_file(path: &Path, timeout_secs: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    while !path.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for marker file '{}'",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_multiturn_followup_reuses_sandbox_blackboard_and_prefix_hash() {
    let ws = TempDirGuard::new("multiturn");
    let sess_dir = ws.path().join("sess");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            { "call_id": "t1_write", "name": "write", "arguments": { "path": "notes.txt", "content": "hello-m2\n" } },
                            { "call_id": "t1_bb", "name": "bb_write", "arguments": { "key": "turn1/status", "layer": "working", "kind": "fact", "value": "written" } }
                        ],
                        "usage": { "input_tokens": 120, "output_tokens": 30, "cached_tokens": 0, "cache_creation_tokens": 40, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Turn 1 completed.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 200, "output_tokens": 20, "cached_tokens": 100, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            { "call_id": "t2_read", "name": "read", "arguments": { "path": "notes.txt", "offset": 1, "limit": 10 } }
                        ],
                        "usage": { "input_tokens": 260, "output_tokens": 25, "cached_tokens": 200, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Turn 2 read notes.txt.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 300, "output_tokens": 18, "cached_tokens": 240, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl, mut event_rx, _hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(sess_dir),
        resume: None,
        initial_prompt: Some("Create notes.txt".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn controller");

    let ev1 = collect_until_idle(&mut event_rx, 10).await;
    let h1 = ctrl.persistent_sandbox().current_handle(ctrl.session_id()).await.expect("h1");
    assert!(ev1.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t)
            if matches!(t.kind, TranscriptKind::Assistant { .. }) && t.content == "Turn 1 completed."
    )));

    ctrl.submit_input("Read notes.txt back").await.expect("submit turn 2");
    let ev2 = collect_until_idle(&mut event_rx, 10).await;
    let h2 = ctrl.persistent_sandbox().current_handle(ctrl.session_id()).await.expect("h2");
    assert_eq!(h1.id, h2.id, "must reuse single SandboxHandle across turns");
    assert!(ev2.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t)
            if matches!(t.kind, TranscriptKind::Assistant { .. }) && t.content == "Turn 2 read notes.txt."
    )));

    let bb_entry = ctrl.blackboard().read("turn1/status").await.expect("bb read").expect("exists");
    assert_eq!(bb_entry.value, json!("written"));

    let all_events = ctrl.event_log().all_events().await.expect("all_events");
    let prefix_hashes: BTreeSet<String> = all_events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ModelRequest { static_prefix_hash, .. } => Some(static_prefix_hash.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(prefix_hashes.len(), 1, "KV-cache static_prefix_hash must remain invariant");

    let metrics = ctrl.metrics_snapshot();
    assert_eq!(metrics.step_count, 4);
    assert_eq!(metrics.usage.input_tokens, 880);
    assert_eq!(metrics.usage.cached_tokens, 540);
    assert!(metrics.cache_hit_rate > 0.60);

    ctrl.shutdown().await.expect("shutdown");
    assert!(ctrl.persistent_sandbox().current_handle(ctrl.session_id()).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_resume_from_session_dir_and_events_jsonl() {
    let ws = TempDirGuard::new("resume");
    let sess_dir = ws.path().join("sess");
    let mock1 = write_mock_script(
        ws.path(),
        "part1.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "First answer.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 100, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Second answer.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 200, "output_tokens": 20, "cached_tokens": 100, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl1, mut rx1, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile: profile.clone(),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(sess_dir.clone()),
        resume: None,
        initial_prompt: Some("Prompt one".to_owned()),
        mock_script: Some(mock1),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn 1");
    collect_until_idle(&mut rx1, 10).await;
    ctrl1.submit_input("Prompt two").await.expect("turn 2");
    collect_until_idle(&mut rx1, 10).await;
    let log_path = ctrl1.log_path().to_path_buf();
    ctrl1.shutdown().await.expect("shutdown 1");

    let mock2 = write_mock_script(
        ws.path(),
        "part2.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Third resumed answer.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 300, "output_tokens": 15, "cached_tokens": 200, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let (ctrl2, mut rx2, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile: profile.clone(),
        workdir: ws.path().to_path_buf(),
        session_dir: None,
        resume: Some(sess_dir),
        initial_prompt: None,
        mock_script: Some(mock2.clone()),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("resume from dir");

    let mut saw_history_replaced = false;
    while let Ok(ev) = rx2.try_recv() {
        if let ControllerEvent::HistoryReplaced(entries) = ev {
            saw_history_replaced = true;
            assert!(entries.iter().any(|e| e.content == "First answer."));
            assert!(entries.iter().any(|e| e.content == "Second answer."));
        }
    }
    assert!(saw_history_replaced);
    assert_eq!(ctrl2.metrics_snapshot().step_count, 2);
    assert_eq!(ctrl2.metrics_snapshot().usage.input_tokens, 300);

    ctrl2.submit_input("Prompt three").await.expect("turn 3");
    collect_until_idle(&mut rx2, 10).await;
    assert_eq!(ctrl2.metrics_snapshot().step_count, 3);
    ctrl2.shutdown().await.expect("shutdown 2");

    let (ctrl3, mut rx3, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: None,
        resume: Some(log_path),
        initial_prompt: None,
        mock_script: Some(mock2),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("resume from jsonl");
    let mut restored_entries = Vec::new();
    while let Ok(ev) = rx3.try_recv() {
        if let ControllerEvent::HistoryReplaced(entries) = ev {
            restored_entries = entries;
        }
    }
    assert!(restored_entries.iter().any(|e| e.content == "Third resumed answer."));
    let all = ctrl3.event_log().all_events().await.expect("all events");
    let hashes: BTreeSet<String> = all
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ModelRequest { static_prefix_hash, .. } => Some(static_prefix_hash.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(hashes.len(), 1);
    ctrl3.shutdown().await.expect("shutdown 3");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_mid_run_steering_inject_records_event_and_skips_wave2() {
    let ws = TempDirGuard::new("steer");
    let fixture_mock =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chat_steering_sync.json");
    let profile = load_local_test_profile(&[]);

    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("Start two-wave task".to_owned()),
        mock_script: Some(fixture_mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn steer");

    wait_for_file(&ws.path().join(".turn_started"), 5).await;
    ctrl.submit_input("Steer: skip wave2 and conclude").await.expect("send steering");
    std::fs::write(ws.path().join(".steer_sent"), "1").expect("touch .steer_sent");

    let events = collect_until_idle(&mut event_rx, 10).await;
    assert!(events.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t)
            if matches!(t.kind, TranscriptKind::Steering { .. })
                && t.content == "Steer: skip wave2 and conclude"
    )));
    assert!(!ws.path().join("after_steer.txt").exists());

    let log_events = ctrl.event_log().all_events().await.expect("events");
    assert!(log_events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::SteeringInject { content, .. } if content == "Steer: skip wave2 and conclude"
    )));
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_single_cancel_turn_cancels_active_turn_without_exiting() {
    let ws = TempDirGuard::new("cancel");
    let mock = write_mock_script(
        ws.path(),
        "cancel.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            {
                                "call_id": "slow_bash",
                                "name": "bash_pty",
                                "arguments": {
                                    "command": "python3 -c \"import pathlib,time; pathlib.Path('.turn_started').write_text('1'); time.sleep(10)\"",
                                    "timeout_ms": 15000
                                }
                            },
                            {
                                "call_id": "pending_read",
                                "name": "read",
                                "arguments": { "path": "never-needed.txt" }
                            }
                        ],
                        "usage": { "input_tokens": 100, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Turn 2 recovered after cancel.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 150, "output_tokens": 15, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("Run slow command".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn cancel");

    wait_for_file(&ws.path().join(".turn_started"), 5).await;
    ctrl.cancel_turn().await.expect("cancel turn");

    let ev1 = collect_until_idle(&mut event_rx, 3).await;
    assert!(ev1.iter().any(|e| matches!(e, ControllerEvent::SystemNotice(msg) if msg.contains("Turn cancelled."))));
    assert!(!ev1.iter().any(|e| matches!(e, ControllerEvent::ShutdownComplete)));

    let hist = ctrl.active_history_snapshot().await;
    let closures: BTreeSet<_> = hist.iter().filter_map(|message| {
        (message.content == "[Cancelled by user]").then_some(message.tool_call_id.as_ref()?)
            .map(qioqio_core::ToolCallId::as_str)
    }).collect();
    assert_eq!(closures, BTreeSet::from(["slow_bash", "pending_read"]));
    let persisted = ctrl.event_log().all_events().await.unwrap();
    for id in closures {
        assert_eq!(persisted.iter().filter(|event| matches!(
            &event.payload,
            EventPayload::ToolResult { call_id, output, .. }
                if call_id.as_str() == id && output.is_error
                    && output.content == "[Cancelled by user]"
                    && output.metadata["cancelled"] == true
        )).count(), 1);
    }

    ctrl.submit_input("Proceed with next turn").await.expect("turn 2");
    let ev2 = collect_until_idle(&mut event_rx, 10).await;
    assert!(ev2.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t) if t.content == "Turn 2 recovered after cancel."
    )));
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_resets_wall_clock_per_turn_so_idle_time_does_not_exhaust_budget() {
    let ws = TempDirGuard::new("wall_clock_per_turn");
    let mock = write_mock_script(
        ws.path(),
        "two_turns.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Turn 1 reply.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 10, "output_tokens": 5 },
                        "finish_reason": "stop"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Turn 2 reply after idle.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 10, "output_tokens": 5 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let mut profile = load_local_test_profile(&[]);
    profile.safety.budget.max_wall_secs = 1;

    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("First turn".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn wall clock test");

    let ev1 = collect_until_idle(&mut event_rx, 10).await;
    assert!(ev1.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t) if t.content == "Turn 1 reply."
    )));

    // Wait longer than max_wall_secs (1s) while idle between turns.
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;

    ctrl.submit_input("Second turn after idle")
        .await
        .expect("submit turn 2");
    let ev2 = collect_until_idle(&mut event_rx, 10).await;
    assert!(
        !ev2.iter().any(|e| matches!(
            e,
            ControllerEvent::SystemNotice(msg) if msg.contains("BudgetExceeded")
        )),
        "idle time between turns must not trigger BudgetExceeded: {ev2:?}"
    );
    assert!(
        ev2.iter().any(|e| matches!(
            e,
            ControllerEvent::TranscriptAdded(t) if t.content == "Turn 2 reply after idle."
        )),
        "expected Turn 2 reply after idle: {ev2:?}"
    );
    ctrl.shutdown().await.expect("shutdown");
}
