use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::controller::{
    ControllerCommand, ControllerEvent, InteractiveSessionController,
};
use qioqio_cli::interactive::mode_switch::{InteractionMode, evaluate_turn05};
use qioqio_cli::interactive::plain::{PlainInputDriver, run_plain_with_driver};
use qioqio_cli::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_core::HarnessPlugin;
use serde_json::{Value, json};

use crate::common::{
    MockScriptBuilder, TestDir, assert_prefix_hash_stable, read_events_jsonl, tool_call,
};
use crate::helpers::{
    RecordingLeasePlugin, ScriptedPlainReader, collect_until_idle, collect_until_idle_into_tui,
    dispatch_tui_action, drain_events_to_tui, isolated_controller_config, isolated_tui_state,
    load_local_dev_profile, render_tui_frame,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e6_turn05_auto_switches_to_code_audit() {
    let prompt = "audit authentication and review security vulnerabilities in src/";
    let started = Instant::now();
    let decision = evaluate_turn05(prompt, "software-dev").expect("Turn-0.5 decision");
    let elapsed = started.elapsed();
    assert_eq!(decision.to_scenario, "code-audit");
    assert!(
        elapsed.as_millis() < 50,
        "deterministic evaluate_turn05 took too long: {elapsed:?}"
    );

    let dir = TestDir::new("e6_t1_audit");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Audit complete.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    ctrl.submit_input(prompt).await.expect("submit");
    let events = collect_until_idle(&mut ev_rx, 10).await;

    let banner_pos = events
        .iter()
        .position(|ev| {
            matches!(
                ev,
                ControllerEvent::Turn05AutoSwitched(Some(b)) if b.to_scenario == "code-audit"
            )
        })
        .expect("Turn05AutoSwitched event missing");
    let req_pos = events.iter().position(|ev| {
        matches!(
            ev,
            ControllerEvent::EventObserved(env)
                if matches!(env.payload, qioqio_core::EventPayload::ModelRequest { .. })
        )
    });
    if let Some(rp) = req_pos {
        assert!(
            banner_pos < rp,
            "Turn-0.5 switch must happen before Turn 1 ModelRequest"
        );
    }

    assert_eq!(
        ctrl.interaction_mode(),
        InteractionMode::Scenario("code-audit".to_owned())
    );
    assert!(ctrl.is_untrusted_repo());
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e6_turn05_zh_prompt_renders_bilingual_banner() {
    let dir = TestDir::new("e6_t1_zh_banner");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "只读安全审计完成。")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::ZhCn);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let mut state = isolated_tui_state(&dir, Locale::ZhCn);
    drain_events_to_tui(&mut ev_rx, &mut state);

    ctrl.submit_input("对仓库进行只读安全审计和代码审查")
        .await
        .expect("submit zh prompt");
    let _ = collect_until_idle_into_tui(&mut ev_rx, &mut state, 10).await;

    assert!(state.turn05_banner.is_some());
    let frame_zh = render_tui_frame(&mut state, 120, 32);
    assert!(
        frame_zh.contains("⚡")
            && frame_zh.contains("code-audit")
            && frame_zh.contains("撤销恢复")
            && frame_zh.contains("Ctrl+Z"),
        "expected bilingual Chinese Turn-0.5 banner:\n{frame_zh}"
    );

    // Also verify English locale banner rendering
    state.set_locale(Locale::EnUs);
    let frame_en = render_tui_frame(&mut state, 120, 32);
    assert!(
        frame_en.contains("⚡")
            && frame_en.contains("code-audit")
            && frame_en.contains("Ctrl+Z Undo"),
        "expected English Turn-0.5 banner:\n{frame_en}"
    );

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e6_ctrl_z_undoes_turn05_switch() {
    let dir = TestDir::new("e6_t1_ctrl_z");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Audit summary.")
        .push_text("worker", "Plain audit summary.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile.clone(), Some(mock.clone()), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let mut state = isolated_tui_state(&dir, Locale::EnUs);
    drain_events_to_tui(&mut ev_rx, &mut state);

    ctrl.submit_input("audit authentication and security review")
        .await
        .expect("submit");
    let _ = collect_until_idle_into_tui(&mut ev_rx, &mut state, 10).await;

    assert!(state.turn05_banner.is_some());
    assert_eq!(
        ctrl.interaction_mode(),
        InteractionMode::Scenario("code-audit".to_owned())
    );

    let action = handle_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL),
    );
    assert_eq!(action, TuiAction::UndoTurn05);
    assert!(state.turn05_banner.is_none());
    dispatch_tui_action(action, &mut state, &ctrl, &mut ev_rx).await;

    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);
    assert_eq!(state.interaction_mode, InteractionMode::Normal);
    let frame = render_tui_frame(&mut state, 120, 32);
    assert!(
        !frame.contains("⚡"),
        "banner must be dismissed after Ctrl+Z:\n{frame}"
    );
    ctrl.shutdown().await.expect("shutdown 1");

    // Plain /undo equivalent
    let mut cfg2 = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    cfg2.session_dir = Some(dir.child("sess_plain_undo"));
    let (ctrl2, ev_rx2, hitl2) = InteractiveSessionController::spawn(cfg2)
        .await
        .expect("spawn 2");
    // Burn the first turn in the mock if needed or use fresh mock; here turn 2 in mock is still queued?
    // MockScriptBuilder above has 2 turns, turn 1 was consumed by ctrl1, turn 2 is unused on disk;
    // Wait: ScriptedMockLlm reads from disk on spawn, so ctrl2 gets both turns.
    let reader = ScriptedPlainReader::from_lines(&[
        "audit security vulnerabilities in auth",
        "/undo",
        "/quit",
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl2.clone(), ev_rx2, hitl2, driver, None, false)
        .await
        .expect("plain undo flow");
    assert_eq!(ctrl2.interaction_mode(), InteractionMode::Normal);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e6_task_scoped_lease_auto_unmounts_after_turn() {
    let dir = TestDir::new("e6_t1_lease");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Turn 1 with lease.")
        .push_text("worker", "Turn 2 without lease.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    assert!(ctrl.lease_manager().tools().is_empty());

    let hits = Arc::new(Mutex::new(Vec::new()));
    let before_count = Arc::new(AtomicUsize::new(0));
    let lease_plugin = Arc::new(RecordingLeasePlugin::new(
        Arc::clone(&hits),
        Arc::clone(&before_count),
    ));
    let lease_id = ctrl
        .lease_manager()
        .attach_lease("turn1-tail", 0, lease_plugin)
        .await
        .expect("attach lease");
    assert_eq!(ctrl.active_turn_leases().await, vec![lease_id]);

    ctrl.submit_input("implement helper in Turn 1")
        .await
        .expect("submit turn 1");
    let _ = collect_until_idle(&mut ev_rx, 10).await;

    assert!(
        ctrl.active_turn_leases().await.is_empty(),
        "lease must auto-unmount after Turn 1"
    );
    let turn1_hits = hits.lock().expect("lock").clone();
    assert!(turn1_hits.contains(&"before_agent"));
    assert!(turn1_hits.contains(&"before_model"));
    assert!(turn1_hits.contains(&"wrap_model_call"));
    assert!(turn1_hits.contains(&"after_model"));
    assert!(turn1_hits.contains(&"on_stop"));
    assert!(turn1_hits.contains(&"after_agent"));
    assert_eq!(before_count.load(Ordering::Relaxed), 1);

    hits.lock().expect("lock").clear();
    ctrl.submit_input("implement helper in Turn 2")
        .await
        .expect("submit turn 2");
    let _ = collect_until_idle(&mut ev_rx, 10).await;

    assert!(
        hits.lock().expect("lock").is_empty(),
        "unmounted lease must NOT fire on Turn 2"
    );
    assert_eq!(before_count.load(Ordering::Relaxed), 1);

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e6_prefix_stability_guard_zero_errors() {
    let dir = TestDir::new("e6_t1_prefix_guard");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Turn 1 audit complete.")
        .push_text("worker", "Plan:\n1. Write result_ok.txt")
        .push_tool_calls(
            "worker",
            "write result",
            vec![tool_call(
                "w_ok",
                "write",
                json!({ "path": "result_ok.txt", "content": "PREFIX_INVARIANT\n" }),
            )],
        )
        .push_text("worker", "Turn 3 write complete.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    // 1. Turn-0.5 switches to code-audit
    ctrl.submit_input("audit security vulnerabilities in src/")
        .await
        .expect("turn 1");
    let ev1 = collect_until_idle(&mut ev_rx, 10).await;
    assert!(!ev1.iter().any(|e| matches!(e, ControllerEvent::ErrorNotice(_))));

    // 2. /undo reverts to Normal
    execute_slash_command(SlashCommand::Undo, &ctrl)
        .await
        .expect("/undo");

    // 3. CycleMode (Shift+Tab) -> PlanMode -> Turn 2
    ctrl.send(ControllerCommand::CycleMode).expect("cycle mode");
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    while ev_rx.try_recv().is_ok() {}
    assert!(ctrl.is_plan_mode());

    ctrl.submit_input("create plan").await.expect("turn 2");
    let ev2 = collect_until_idle(&mut ev_rx, 10).await;
    assert!(!ev2.iter().any(|e| matches!(e, ControllerEvent::ErrorNotice(_))));

    // 4. /approve + Task-Scoped Lease -> Turn 3
    execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("/approve");
    let hits = Arc::new(Mutex::new(Vec::new()));
    let before = Arc::new(AtomicUsize::new(0));
    ctrl.lease_manager()
        .attach_lease("final-turn", 2, Arc::new(RecordingLeasePlugin::new(hits, before)))
        .await
        .expect("attach lease");
    ctrl.submit_input("execute plan").await.expect("turn 3");
    let ev3 = collect_until_idle(&mut ev_rx, 10).await;
    assert!(!ev3.iter().any(|e| matches!(e, ControllerEvent::ErrorNotice(_))));
    assert_eq!(dir.read_file("result_ok.txt"), "PREFIX_INVARIANT\n");

    assert!(
        ctrl.prefix_guard_epochs().into_iter().all(|e| e == 0),
        "PrefixStabilityGuard epochs must all remain 0"
    );
    let events = read_events_jsonl(ctrl.log_path());
    assert_prefix_hash_stable(&events);

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e6_turn05_skipped_after_turn_zero() {
    let dir = TestDir::new("e6_t2_skip_turn2");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Added function.")
        .push_text("worker", "Audited in same session.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    // Turn 1: regular coding -> stays software-dev
    ctrl.submit_input("implement add function")
        .await
        .expect("turn 1");
    let ev1 = collect_until_idle(&mut ev_rx, 10).await;
    assert!(
        !ev1.iter()
            .any(|e| matches!(e, ControllerEvent::Turn05AutoSwitched(Some(_))))
    );
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);

    // Turn 2: audit prompt -> MUST NOT auto-switch mid-session (KV-cache protection)
    ctrl.submit_input("audit security vulnerabilities in src/")
        .await
        .expect("turn 2");
    let ev2 = collect_until_idle(&mut ev_rx, 10).await;
    assert!(
        !ev2.iter()
            .any(|e| matches!(e, ControllerEvent::Turn05AutoSwitched(Some(_)))),
        "Turn-0.5 must NOT fire on turn_index > 0"
    );
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);

    let events = read_events_jsonl(ctrl.log_path());
    assert_prefix_hash_stable(&events);
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e6_ambiguous_dev_prompt_no_switch_no_banner() {
    let dir = TestDir::new("e6_t2_ambiguous");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Fixed typo in README.md.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let mut state = isolated_tui_state(&dir, Locale::EnUs);
    drain_events_to_tui(&mut ev_rx, &mut state);

    ctrl.submit_input("fix typo in README.md")
        .await
        .expect("submit");
    let evs = collect_until_idle_into_tui(&mut ev_rx, &mut state, 10).await;

    assert!(
        !evs.iter()
            .any(|e| matches!(e, ControllerEvent::Turn05AutoSwitched(Some(_))))
    );
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);
    assert!(state.turn05_banner.is_none());
    let frame = render_tui_frame(&mut state, 120, 32);
    assert!(!frame.contains("⚡"));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e6_turn05_pentest_trigger() {
    let dir = TestDir::new("e6_t2_pentest");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Recon started.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    ctrl.submit_input("pentest exploit target 10.0.0.1/24")
        .await
        .expect("submit");
    let evs = collect_until_idle(&mut ev_rx, 10).await;

    assert!(evs.iter().any(|e| matches!(
        e,
        ControllerEvent::Turn05AutoSwitched(Some(b)) if b.to_scenario == "pentest-ctf"
    )));
    assert_eq!(
        ctrl.interaction_mode(),
        InteractionMode::Scenario("pentest-ctf".to_owned())
    );
    assert!(ctrl.is_untrusted_repo());

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e6_ctrl_z_when_no_snapshot_is_noop() {
    let dir = TestDir::new("e6_t2_ctrl_z_noop");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let mut state = isolated_tui_state(&dir, Locale::EnUs);
    drain_events_to_tui(&mut ev_rx, &mut state);

    let act = handle_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL),
    );
    assert_eq!(act, TuiAction::None);
    assert_eq!(state.interaction_mode, InteractionMode::Normal);

    let SlashOutcome::Output(out) = execute_slash_command(SlashCommand::Undo, &ctrl)
        .await
        .expect("/undo noop")
    else {
        panic!("expected Output");
    };
    assert_eq!(out, tr(Locale::EnUs, TextKey::Turn05NothingToUndo));
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e6_lease_revoked_even_on_turn_cancellation() {
    let dir = TestDir::new("e6_t2_lease_cancel");
    let mock = MockScriptBuilder::new()
        .push_transient_error("worker", 429, "slow down for cancel test")
        .push_text("worker", "Turn 2 clean.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let hits1 = Arc::new(Mutex::new(Vec::new()));
    let before1 = Arc::new(AtomicUsize::new(0));
    let lease_id = ctrl
        .lease_manager()
        .attach_lease(
            "cancel-tail",
            0,
            Arc::new(RecordingLeasePlugin::new(
                Arc::clone(&hits1),
                Arc::clone(&before1),
            )),
        )
        .await
        .expect("attach lease");
    assert_eq!(ctrl.active_turn_leases().await, vec![lease_id]);

    ctrl.submit_input("turn that gets cancelled")
        .await
        .expect("submit 1");
    ctrl.cancel_turn().await.expect("cancel turn");
    let _ = collect_until_idle(&mut ev_rx, 10).await;

    assert!(
        ctrl.active_turn_leases().await.is_empty(),
        "lease must be revoked on turn cancellation"
    );

    // Ensure Turn 2 runs cleanly without stale Turn 1 lease hooks
    let count_after_cancel = before1.load(Ordering::Relaxed);
    let _ = Value::Null;
    ctrl.submit_input("clean turn 2").await.expect("submit 2");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert_eq!(
        before1.load(Ordering::Relaxed),
        count_after_cancel,
        "revoked lease must not fire on Turn 2"
    );

    ctrl.shutdown().await.expect("shutdown");
}
