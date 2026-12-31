use std::path::PathBuf;

use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, EventPayload, IntentClaim,
    JsonlTreeEventLog,
};
use qioqio_plugins::m10_safety_guard::{ApprovalResponse, AskUserResponse};
use serde_json::json;

use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, RunUiState, TranscriptKind,
};
use crate::interactive::hitl::HitlUiRequest;
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use crate::interactive::tests::{
    TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script,
};
use crate::wiring::{compute_replay_stats, format_replay_stats_text};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_slash_stats_tree_bb_clear_and_compact() {
    let ws = TempDirGuard::new("slash");
    let pinned_overlay = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/overlay_compact_pinned.toml");
    let compact_mock =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chat_compact_spill.json");
    std::fs::write(ws.path().join("large_input.txt"), "hello world\n".repeat(100))
        .expect("write large_input");

    let profile = load_local_test_profile(&[pinned_overlay]);
    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("[PINNED] Keep architecture clean.\nRead large_input.txt".to_owned()),
        mock_script: Some(compact_mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn slash");
    collect_until_idle(&mut event_rx, 10).await;

    ctrl.submit_input("Write summary.txt").await.expect("turn 2");
    collect_until_idle(&mut event_rx, 10).await;

    // 1. /stats matches compute_replay_stats + format_replay_stats_text over active lineage
    let SlashOutcome::Output(stats_out) =
        execute_slash_command(SlashCommand::Stats, &ctrl).await.expect("/stats")
    else {
        panic!("expected Output from /stats");
    };
    let head = ctrl.event_log().head().await.expect("head");
    let lineage = ctrl
        .event_log()
        .lineage(head.as_ref().expect("head some"))
        .await
        .expect("lineage");
    let expected_stats = format_replay_stats_text(&json!({
        "head": head.as_ref().map(qioqio_core::EventId::as_str),
        "count": lineage.len(),
        "stats": compute_replay_stats(&lineage),
    }));
    assert_eq!(stats_out, expected_stats);

    // 2. /bb & /bb read <key> with entry + active IntentClaim lease
    ctrl.blackboard()
        .write(BlackboardEntry::new(
            "audit/finding_1",
            BlackboardLayer::Working,
            BlackboardEntryKind::Finding,
            json!({"severity": "high"}),
            AgentId::from_string("worker"),
        ))
        .await
        .expect("bb write");
    ctrl.blackboard()
        .claim_intent(IntentClaim::new(
            "audit/finding_1",
            AgentId::from_string("worker"),
            120,
            Some("investigating".to_owned()),
        ))
        .await
        .expect("claim intent");

    let SlashOutcome::Output(bb_list_out) =
        execute_slash_command(SlashCommand::BbList, &ctrl).await.expect("/bb")
    else {
        panic!("expected Output from /bb");
    };
    assert!(bb_list_out.contains("audit/finding_1"));
    assert!(bb_list_out.contains("lease=120s"));

    let SlashOutcome::Output(bb_read_out) =
        execute_slash_command(SlashCommand::BbRead("audit/finding_1".to_owned()), &ctrl)
            .await
            .expect("/bb read")
    else {
        panic!("expected Output from /bb read");
    };
    assert!(bb_read_out.contains("severity"));
    assert!(bb_read_out.contains("intent_lock: owner=worker"));

    let SlashOutcome::Output(bb_missing) =
        execute_slash_command(SlashCommand::BbRead("missing/key".to_owned()), &ctrl)
            .await
            .expect("/bb read missing")
    else {
        panic!("expected Output");
    };
    assert!(bb_missing.contains("not found"));

    // 3. /clear leaves events.jsonl & active_history untouched
    let raw_jsonl_before = std::fs::read(ctrl.log_path()).expect("read events.jsonl");
    let hist_before = ctrl.active_history_snapshot().await;
    let clear_res = execute_slash_command(SlashCommand::Clear, &ctrl)
        .await
        .expect("/clear");
    assert_eq!(clear_res, SlashOutcome::ClearView);
    assert_eq!(std::fs::read(ctrl.log_path()).expect("read after clear"), raw_jsonl_before);
    assert_eq!(ctrl.active_history_snapshot().await, hist_before);

    // 4. /compact preserves pinned_constraints and records CompactionCheckpoint
    let SlashOutcome::Output(compact_msg) =
        execute_slash_command(SlashCommand::Compact(None), &ctrl).await.expect("/compact")
    else {
        panic!("expected Output from /compact");
    };
    assert!(compact_msg.contains("Compacted history"));
    let compacted_hist = ctrl.active_history_snapshot().await;
    assert!(compacted_hist[0].content.starts_with("Pinned constraints:\n"));
    assert!(compacted_hist[0].content.contains("[PINNED] Keep architecture clean."));
    assert!(compacted_hist[1].content.starts_with("Compaction summary:\n"));

    let all_after_compact = ctrl.event_log().all_events().await.expect("all events");
    assert!(all_after_compact.iter().any(|e| matches!(
        &e.payload,
        EventPayload::CompactionCheckpoint { pinned_constraints_hash, .. } if !pinned_constraints_hash.is_empty()
    )));

    ctrl.submit_input("Final post-compact check").await.expect("turn 3");
    collect_until_idle(&mut event_rx, 10).await;

    // 5. /tree & /tree rollback <first_assistant_id_prefix>
    let SlashOutcome::Output(tree_out) =
        execute_slash_command(SlashCommand::Tree, &ctrl).await.expect("/tree")
    else {
        panic!("expected Output from /tree");
    };
    assert!(tree_out.contains("[HEAD]"));

    let first_reply_id = all_after_compact
        .iter()
        .find(|e| matches!(&e.payload, EventPayload::ModelResponse { content, .. } if content == "Read large_input.txt cleanly."))
        .expect("find turn 1 reply")
        .id
        .clone();
    let prefix = &first_reply_id.as_str()[..8];
    let SlashOutcome::HistorySynced { entries, metrics, .. } =
        execute_slash_command(SlashCommand::TreeRollback(prefix.to_owned()), &ctrl)
            .await
            .expect("/tree rollback")
    else {
        panic!("expected HistorySynced");
    };
    assert_eq!(metrics.head_event_id.as_deref(), Some(first_reply_id.as_str()));
    assert!(!entries.iter().any(|e| e.content.contains("Post-compaction")));

    let reopened = JsonlTreeEventLog::open(ctrl.log_path()).expect("reopen log");
    let head_on_disk = qioqio_core::EventLog::head(&reopened).await.expect("disk head");
    assert_eq!(head_on_disk, Some(first_reply_id));
    assert!(ctrl.active_history_snapshot().await.iter().all(|m| !m.content.contains("Post-compaction")));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_channel_hitl_approver_wired_and_emits_awaiting_approval() {
    let ws = TempDirGuard::new("hitl");
    std::fs::write(ws.path().join("doomed.txt"), "bye\n").expect("write doomed");
    let mock = write_mock_script(
        ws.path(),
        "hitl.json",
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
                            { "call_id": "ask_1", "name": "ask_user", "arguments": { "question": "Delete doomed.txt?", "options": ["yes", "no"] } }
                        ],
                        "usage": { "input_tokens": 80, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            { "call_id": "rm_ok", "name": "bash_pty", "arguments": { "command": "rm -f doomed.txt" } }
                        ],
                        "usage": { "input_tokens": 110, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Deleted after approval.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 140, "output_tokens": 15, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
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
                            { "call_id": "rm_reject", "name": "bash_pty", "arguments": { "command": "rm -rf ./protected_dir" } }
                        ],
                        "usage": { "input_tokens": 160, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Keeping protected_dir after operator denial.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 175, "output_tokens": 15, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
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
                            { "call_id": "rm_disconnected", "name": "bash_pty", "arguments": { "command": "rm -rf ./protected_dir" } }
                        ],
                        "usage": { "input_tokens": 190, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Stopped without deleting protected_dir.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 205, "output_tokens": 15, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profile = load_local_test_profile(&[]);
    let (ctrl, mut event_rx, mut hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: Some("Ask and delete doomed.txt".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn hitl");

    let responder = tokio::spawn(async move {
        match hitl_rx.recv().await.expect("ask_user req") {
            HitlUiRequest::AskUser { request, reply } => {
                assert_eq!(request.question, "Delete doomed.txt?");
                let _ = reply.send(AskUserResponse { answered: true, answer: "yes".to_owned() });
            }
            other => panic!("expected AskUser, got {other:?}"),
        }
        match hitl_rx.recv().await.expect("approve req") {
            HitlUiRequest::Approve { request, reply } => {
                assert_eq!(request.tool_name, "bash_pty");
                let _ = reply.send(ApprovalResponse { approved: true, note: Some("go ahead".to_owned()) });
            }
            other => panic!("expected Approve, got {other:?}"),
        }
        hitl_rx
    });

    let ev1 = collect_until_idle(&mut event_rx, 10).await;
    let mut hitl_rx = responder.await.expect("responder 1");
    assert!(!ws.path().join("doomed.txt").exists());
    assert!(ev1.iter().any(|e| matches!(e, ControllerEvent::StatusChanged(RunUiState::AwaitingApproval))));

    std::fs::create_dir_all(ws.path().join("protected_dir")).expect("mkdir protected");
    ctrl.submit_input("Try removing protected_dir").await.expect("turn 2");
    let rejector = tokio::spawn(async move {
        match hitl_rx.recv().await.expect("reject req") {
            HitlUiRequest::Approve { reply, .. } => {
                let _ = reply.send(ApprovalResponse { approved: false, note: Some("denied in test".to_owned()) });
            }
            other => panic!("expected Approve, got {other:?}"),
        }
        hitl_rx
    });
    let ev2 = collect_until_idle(&mut event_rx, 10).await;
    let hitl_rx = rejector.await.expect("responder 2");
    assert!(ws.path().join("protected_dir").exists());
    assert!(ev2.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t)
            if matches!(t.kind, TranscriptKind::HookDecision { ref decision, .. } if decision == "block")
    )));
    assert!(ev2.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t)
            if matches!(t.kind, TranscriptKind::ToolResult { is_error: true, .. })
                && t.content.contains("denied in test")
    )));

    // 3. Disconnect fail-closed on Turn 3 (soft block, protected_dir stays intact)
    drop(hitl_rx);
    ctrl.submit_input("Try removing protected_dir while disconnected")
        .await
        .expect("turn 3");
    let ev3 = collect_until_idle(&mut event_rx, 10).await;
    assert!(ws.path().join("protected_dir").exists());
    assert!(ev3.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t)
            if matches!(t.kind, TranscriptKind::HookDecision { ref decision, .. } if decision == "block")
    )));
    assert!(ev3.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(t)
            if matches!(t.kind, TranscriptKind::ToolResult { is_error: true, .. })
                && (t.content.contains("fail-closed") || t.content.contains("HARNESS_POLICY_BLOCK"))
    )));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_error_recovery_emits_error_notice_and_returns_idle() {
    let ws = TempDirGuard::new("err");
    let mock = write_mock_script(
        ws.path(),
        "err.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "error",
                    "error": { "kind": "permanent", "message": "simulated upstream failure" }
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
        initial_prompt: Some("Trigger error".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn err");

    let events = collect_until_idle(&mut event_rx, 10).await;
    assert!(events.iter().any(|e| matches!(e, ControllerEvent::ErrorNotice(msg) if msg.contains("simulated upstream failure"))));
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_git_worktree_reuses_sandbox_and_merges_on_shutdown() {
    let ws = TempDirGuard::new("ctrl_wt");
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(ws.path())
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    std::fs::write(ws.path().join("README.md"), "base\n").expect("write readme");
    run_git(&["add", "README.md"]);
    run_git(&["commit", "-m", "initial"]);

    let mock_dir = TempDirGuard::new("ctrl_wt_mock");
    let mock = write_mock_script(
        mock_dir.path(),
        "wt.json",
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
                            { "call_id": "wt1", "name": "write", "arguments": { "path": "wt_file1.txt", "content": "one\n" } }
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
                        "content": "Turn 1 in worktree done.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 120, "output_tokens": 15, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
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
                            { "call_id": "wt2", "name": "write", "arguments": { "path": "wt_file2.txt", "content": "two\n" } }
                        ],
                        "usage": { "input_tokens": 140, "output_tokens": 20, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "tool_calls"
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Turn 2 in worktree done.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 160, "output_tokens": 15, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0 },
                        "finish_reason": "stop"
                    }
                }
            ]
        }),
    );

    let profiles_dir = crate::wiring::resolve_profiles_dir(None);
    let mut profile = crate::wiring::load_effective_profile(
        &profiles_dir,
        None,
        Some("software-dev"),
        &[],
        Some(&qioqio_profiles::CliOverrides::default()),
    )
    .expect("load software-dev");
    profile.plugins.config.m07_deterministic_verifier.stop_verify_commands.clear();
    profile.plugins.config.m07_deterministic_verifier.poc_replay_command = None;

    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: None,
        resume: None,
        initial_prompt: Some("Write wt_file1.txt".to_owned()),
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: crate::i18n::Locale::EnUs,
        qioqio_home: None,
    })
    .await
    .expect("spawn wt");

    let ev1 = collect_until_idle(&mut event_rx, 10).await;
    let h1 = ctrl.persistent_sandbox().current_handle(ctrl.session_id()).await.expect("h1");
    assert_ne!(h1.work_dir, ws.path());
    assert!(
        h1.work_dir.join("wt_file1.txt").exists(),
        "wt_file1.txt missing in {}; ev1={ev1:?}",
        h1.work_dir.display()
    );
    assert!(!ws.path().join("wt_file1.txt").exists(), "must not merge before shutdown");

    ctrl.submit_input("Write wt_file2.txt").await.expect("turn 2");
    let ev2 = collect_until_idle(&mut event_rx, 10).await;
    let h2 = ctrl.persistent_sandbox().current_handle(ctrl.session_id()).await.expect("h2");
    assert_eq!(h1.id, h2.id);
    assert!(h2.work_dir.join("wt_file2.txt").exists());
    assert!(!ws.path().join("wt_file2.txt").exists());

    ctrl.shutdown().await.expect("shutdown");
    let mut shut_events = Vec::new();
    while let Ok(ev) = event_rx.try_recv() {
        shut_events.push(ev);
    }
    assert!(
        !shut_events.iter().any(|e| matches!(e, ControllerEvent::ErrorNotice(_))),
        "unexpected shutdown error: ev1={ev1:?}, ev2={ev2:?}, shut={shut_events:?}"
    );
    assert!(
        ws.path().join("wt_file1.txt").exists(),
        "shutdown must merge wt_file1; ev1={ev1:?}, ev2={ev2:?}, shut={shut_events:?}"
    );
    assert!(ws.path().join("wt_file2.txt").exists(), "shutdown must merge wt_file2");
    assert!(!h1.work_dir.exists(), "worktree must be torn down on shutdown");
}
