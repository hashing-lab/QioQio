use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::Locale;
use qioqio_cli::interactive::controller::{
    ControllerEvent, ControllerSpawnOptions, InteractiveSessionController,
};
use qioqio_cli::interactive::mode_switch::InteractionMode;
use qioqio_cli::interactive::palette::PaletteMode;
use qioqio_cli::interactive::plain::{PlainInputDriver, run_plain_with_driver};
use qioqio_cli::interactive::plan_lease::CORE_PLAN_BLACKBOARD_KEY;
use qioqio_cli::interactive::seed::AUTH_SEEDS_BLACKBOARD_KEY;
use qioqio_cli::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_cli::interactive::tui_palette::execute_composer_submission;
use serde_json::{Value, json};

use crate::common::{
    HarnessCmd, MockScriptBuilder, PtyStep, TestDir, assert_prefix_hash_stable,
    assert_pty_restored, assert_session_log_clean, count_payload_type, read_events_jsonl,
    tool_call,
};
use crate::helpers::{
    RecordingBackendHook, RecordingLeasePlugin, ScriptedPlainReader, collect_until_idle,
    collect_until_idle_into_tui, dispatch_tui_action, drain_events_to_tui,
    isolated_controller_config, isolated_tui_state, load_local_dev_profile, render_tui_frame,
    seed_prior_session, write_sample_login_har,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_p2_turn05_to_audit_isolates_subsequent_memory() {
    let dir = TestDir::new("p2_turn05_mem_iso");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Audit turn 1 done.")
        .push_text("worker", "Summary turn 2 done.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    ctrl.submit_input("audit authentication and security vulnerabilities")
        .await
        .expect("turn 1");
    let ev1 = collect_until_idle(&mut ev_rx, 10).await;
    assert!(ev1.iter().any(|e| matches!(
        e,
        ControllerEvent::Turn05AutoSwitched(Some(b)) if b.to_scenario == "code-audit"
    )));
    assert!(ctrl.is_untrusted_repo());

    ctrl.submit_input("# UNTRUSTED_SECRET_PIN_99")
        .await
        .expect("submit # memory");
    let mem_ev = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
        .await
        .expect("timed out waiting for memory SystemNotice")
        .expect("event channel closed");
    assert!(
        matches!(
            &mem_ev,
            ControllerEvent::SystemNotice(msg) if msg.contains("untrusted")
        ),
        "expected untrusted memory notice, got: {mem_ev:?}"
    );
    assert!(dir.read_file(".qioqio/MEMORY.md").contains("UNTRUSTED_SECRET_PIN_99"));

    ctrl.submit_input("summarize findings")
        .await
        .expect("turn 2");
    let _ = collect_until_idle(&mut ev_rx, 10).await;

    let events = read_events_jsonl(ctrl.log_path());
    assert_eq!(count_payload_type(&events, "model_request"), 2);
    let turn2_reqs: Vec<&Value> = events
        .iter()
        .filter(|ev| ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .collect();
    let req2_str = serde_json::to_string(turn2_reqs[1]).expect("serialize");
    assert!(
        !req2_str.contains("UNTRUSTED_SECRET_PIN_99"),
        "untrusted MEMORY.md must NOT leak into Turn 2 model_request: {req2_str}"
    );
    assert_prefix_hash_stable(&events);

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_p4_turn05_ctrl_z_plan_approve_lease_prefix_invariant() {
    let dir = TestDir::new("p4_choreography");
    dir.write_file("spec.txt", "SPEC_READ_OK\n");

    let mock = MockScriptBuilder::new()
        .push_text("worker", "Architecture comparison ready.")
        .push_tool_calls(
            "worker",
            "read spec and try blocked write",
            vec![
                tool_call("r1", "read", json!({ "path": "spec.txt" })),
                tool_call(
                    "w_blk",
                    "write",
                    json!({ "path": "p4_blocked.txt", "content": "nope" }),
                ),
            ],
        )
        .push_text("worker", "Plan:\n1. Write p4_final.txt")
        .push_tool_calls(
            "worker",
            "write final artifact",
            vec![tool_call(
                "w_ok",
                "write",
                json!({ "path": "p4_final.txt", "content": "P4_CHOREOGRAPHY_OK\n" }),
            )],
        )
        .push_text("worker", "Finalized p4_final.txt.")
        .write_to(&dir, "mock.json");

    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let mut state = isolated_tui_state(&dir, Locale::EnUs);
    drain_events_to_tui(&mut ev_rx, &mut state);

    // 1. Turn-0.5 switches to general-collab-proposal
    ctrl.submit_input("analyze system architecture and compare options")
        .await
        .expect("turn 1");
    let _ = collect_until_idle_into_tui(&mut ev_rx, &mut state, 10).await;
    assert_eq!(
        ctrl.interaction_mode(),
        InteractionMode::Scenario("general-collab-proposal".to_owned())
    );

    // 2. Ctrl+Z restores Normal
    let undo_act = handle_key_event(
        &mut state,
        KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL),
    );
    assert_eq!(undo_act, TuiAction::UndoTurn05);
    dispatch_tui_action(undo_act, &mut state, &ctrl, &mut ev_rx).await;
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);

    // 3. Shift+Tab enters Plan Mode -> Turn 2
    let plan_act = handle_key_event(&mut state, KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
    assert_eq!(plan_act, TuiAction::SwitchMode(InteractionMode::PlanMode));
    dispatch_tui_action(plan_act, &mut state, &ctrl, &mut ev_rx).await;
    assert!(ctrl.is_plan_mode());

    ctrl.submit_input("inspect spec.txt and draft plan")
        .await
        .expect("turn 2");
    let _ = collect_until_idle_into_tui(&mut ev_rx, &mut state, 10).await;
    assert!(!dir.exists("p4_blocked.txt"));

    // 4. /approve + Task-Scoped Lease -> Turn 3
    execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("/approve");
    drain_events_to_tui(&mut ev_rx, &mut state);
    assert!(!ctrl.is_plan_mode());

    let hits = Arc::new(Mutex::new(Vec::new()));
    let before = Arc::new(AtomicUsize::new(0));
    ctrl.lease_manager()
        .attach_lease(
            "p4-lease",
            2,
            Arc::new(RecordingLeasePlugin::new(Arc::clone(&hits), Arc::clone(&before))),
        )
        .await
        .expect("attach lease");
    ctrl.submit_input("execute approved write")
        .await
        .expect("turn 3");
    let _ = collect_until_idle_into_tui(&mut ev_rx, &mut state, 10).await;

    assert_eq!(dir.read_file("p4_final.txt"), "P4_CHOREOGRAPHY_OK\n");
    assert!(ctrl.active_turn_leases().await.is_empty());
    assert_eq!(before.load(Ordering::Relaxed), 1);
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    let events = read_events_jsonl(ctrl.log_path());
    assert_prefix_hash_stable(&events);
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_p6_team_seed_and_targeted_at_steering() {
    let dir = TestDir::new("p6_team_seed_steer");
    let raw_cookie = "ctf_secret_cookie_99887766";
    let raw_bearer = "ctf_bearer_token_12345678";

    let hook = Arc::new(RecordingBackendHook::default());
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn_with_options(
        cfg,
        ControllerSpawnOptions {
            backend_hook: Arc::clone(&hook) as Arc<_>,
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn");

    execute_slash_command(SlashCommand::Team(Some("ctf-strike".to_owned())), &ctrl)
        .await
        .expect("/team ctf-strike");

    let seed_cmd = format!(
        "curl 'https://ctf.example.test/api/flag' -H 'Cookie: session={raw_cookie}' -H 'Authorization: Bearer {raw_bearer}'"
    );
    let SlashOutcome::Output(seed_out) =
        execute_slash_command(SlashCommand::Seed(seed_cmd), &ctrl)
            .await
            .expect("/seed")
    else {
        panic!("expected Output");
    };
    assert!(seed_out.contains("core:auth_seeds"));
    assert!(!seed_out.contains(raw_cookie));
    assert!(!seed_out.contains(raw_bearer));

    let bb_seed = ctrl
        .blackboard()
        .read(AUTH_SEEDS_BLACKBOARD_KEY)
        .await
        .expect("read")
        .expect("core:auth_seeds");
    assert_eq!(bb_seed.value["origin"], json!("https://ctf.example.test"));
    let bb_str = bb_seed.value.to_string();
    assert!(!bb_str.contains(raw_cookie));
    assert!(!bb_str.contains(raw_bearer));

    ctrl.submit_input("@recon check target")
        .await
        .expect("@recon steer");
    let _ = collect_until_idle(&mut ev_rx, 10).await;

    assert!(hook.snapshot().iter().any(|c| c == "steer:recon:check target"));
    assert!(
        ctrl.blackboard()
            .read("swarm:steering:recon")
            .await
            .expect("bb")
            .is_some()
    );
    let log_text = std::fs::read_to_string(ctrl.log_path()).expect("read events.jsonl");
    assert!(!log_text.contains(raw_cookie));
    assert!(!log_text.contains(raw_bearer));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_p7_tui_hud_tab_focus_plus_history_palette() {
    let dir = TestDir::new("p7_hud_history");
    let prior_dir = seed_prior_session(
        &dir,
        "prior_hist_s1",
        "legacy_oauth_token_fix investigation",
        "Legacy OAuth fix completed.",
    )
    .await;
    assert!(prior_dir.join("events.jsonl").is_file());

    let profile = load_local_dev_profile(&dir);
    let mut cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    cfg.session_dir = Some(dir.qioqio_home().join("sessions/active_s2"));
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn active");

    let mut state = isolated_tui_state(&dir, Locale::EnUs);
    state.set_session_dir(dir.qioqio_home().join("sessions/active_s2"));
    drain_events_to_tui(&mut ev_rx, &mut state);

    execute_slash_command(SlashCommand::Team(Some("dev-squad".to_owned())), &ctrl)
        .await
        .expect("/team dev-squad");
    drain_events_to_tui(&mut ev_rx, &mut state);

    // Tab twice: None -> architect -> worker
    let a1 = handle_key_event(&mut state, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    dispatch_tui_action(a1, &mut state, &ctrl, &mut ev_rx).await;
    let a2 = handle_key_event(&mut state, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    dispatch_tui_action(a2, &mut state, &ctrl, &mut ev_rx).await;
    assert_eq!(state.hud.focused_name(), "worker");
    let focused_frame = render_tui_frame(&mut state, 120, 32);
    assert!(focused_frame.contains("[Focus: worker]"), "{focused_frame}");

    // Open /history FTS5 palette and select prior session
    let _ = execute_composer_submission(&mut state, "/history legacy_oauth".to_owned());
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::HistorySearch));
    let pal_frame = render_tui_frame(&mut state, 120, 32);
    assert!(
        pal_frame.contains("legacy_oauth") || pal_frame.contains("Legacy OAuth"),
        "expected history hit in palette:\n{pal_frame}"
    );

    let enter_act = handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(enter_act, TuiAction::SubmitInput(ref cmd) if cmd.starts_with("/resume ")));
    dispatch_tui_action(enter_act, &mut state, &ctrl, &mut ev_rx).await;

    assert!(
        state
            .items
            .iter()
            .any(|it| it.entry.content.contains("Legacy OAuth fix completed")),
        "expected resumed session transcript in state.items"
    );
    let synced_frame = render_tui_frame(&mut state, 120, 32);
    assert!(synced_frame.contains("Steps: 1"), "{synced_frame}");
    assert!(synced_frame.contains("[Focus: main]"), "{synced_frame}");
    assert!(synced_frame.contains("Legacy OAuth"), "{synced_frame}");

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_p8_plain_input_driver_full_delta_loop() {
    let dir = TestDir::new("p8_plain_full_loop");
    let raw_cookie = "p8_secret_cookie_9999";
    let raw_bearer = "p8_secret_bearer_8888";
    write_sample_login_har(&dir, "login.har", raw_cookie, raw_bearer);

    let mock = MockScriptBuilder::new()
        .push_text("worker", "Plain loop plan draft.")
        .write_to(&dir, "mock.json");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let reader = ScriptedPlainReader::from_lines(&[
        "# plain delta loop memory",
        "/doctor",
        "/seed login.har",
        "/plan",
        "draft plan for delta loop",
        "/approve",
        "/team dev-squad",
        "/focus worker",
        "/graph",
        "/detach",
        "/quit",
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl.clone(), ev_rx, hitl_rx, driver, None, false)
        .await
        .expect("run_plain_with_driver");

    assert!(dir.read_file(".qioqio/MEMORY.md").contains("plain delta loop memory"));
    let plan = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("bb")
        .expect("core:plan");
    assert_eq!(plan.value["approved"], json!(true));
    assert!(
        ctrl.blackboard()
            .read(AUTH_SEEDS_BLACKBOARD_KEY)
            .await
            .expect("bb")
            .is_some()
    );
    assert!(
        ctrl.blackboard()
            .read("swarm:team_preset")
            .await
            .expect("bb")
            .is_some()
    );
    assert!(
        ctrl.blackboard()
            .read("swarm:detached")
            .await
            .expect("bb")
            .is_some()
    );
}

#[test]
fn t4_s1_pty_tui_full_stack_delta_journey() {
    let dir = TestDir::new("s1_pty_tui_delta");
    let sess = dir.child(".qioqio/sessions/s1_pty");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "PTY reply unused.")
        .write_to(&dir, "mock.json");

    let outcome = HarnessCmd::new(&dir)
        .env("QIOQIO_LOG", "info")
        .args(["chat", "--ui", "tui", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .run_in_pty(
            120,
            32,
            &[
                PtyStep::WaitForPtyContains {
                    substr: "Transcript".to_owned(),
                    timeout_ms: 8000,
                },
                PtyStep::SendLineCr("# pty memory note".to_owned()),
                PtyStep::WaitForFile {
                    path: dir.child(".qioqio/MEMORY.md"),
                    timeout_ms: 5000,
                },
                PtyStep::SendBytes(b"\x1b[Z".to_vec()),
                PtyStep::WaitForPtyContains {
                    substr: "Plan Mode".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::SendLineCr("/doctor".to_owned()),
                PtyStep::WaitForPtyContains {
                    substr: "mux".to_owned(),
                    timeout_ms: 5000,
                },
                PtyStep::Resize { cols: 80, rows: 24 },
                PtyStep::SleepMs(150),
                PtyStep::SendLineCr("/quit".to_owned()),
            ],
            Duration::from_secs(25),
        );

    assert_eq!(outcome.status_code, 0, "PTY stderr/text:\n{}", outcome.stripped_text());
    assert_pty_restored(&outcome.raw_bytes, outcome.cooked_restored);
    assert_session_log_clean(&sess, true, &[]);
    assert!(dir.read_file(".qioqio/MEMORY.md").contains("pty memory note"));
}

#[test]
fn t4_s2_piped_plain_security_audit_workflow() {
    let dir = TestDir::new("s2_piped_audit");
    let sess = dir.child(".qioqio/sessions/s2_audit");
    let raw_cookie = "s2_secret_cookie_999111";
    let raw_bearer = "s2_secret_bearer_888222";
    write_sample_login_har(&dir, "login.har", raw_cookie, raw_bearer);

    let mock = MockScriptBuilder::new()
        .push_text("worker", "Audit report: initial inspection done.")
        .push_tool_calls(
            "worker",
            "blocked write in plan",
            vec![tool_call(
                "s2_blk",
                "write",
                json!({ "path": "s2_blocked.txt", "content": "nope" }),
            )],
        )
        .push_text("worker", "Plan:\n1. Write s2_approved.txt")
        .push_tool_calls(
            "worker",
            "approved write",
            vec![tool_call(
                "s2_ok",
                "write",
                json!({ "path": "s2_approved.txt", "content": "AUDIT_PATCH_APPLIED\n" }),
            )],
        )
        .push_text("worker", "Remediation patch applied.")
        .write_to(&dir, "mock.json");

    // Omit --profile and --profile-overlay so explicit_profile == false and Turn-0.5 is active
    let mut driver = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&mock)
        .spawn_piped(dir.path());

    // 1. Turn 1 audit prompt triggers Turn-0.5 -> code-audit
    driver.send_line("audit authentication and security vulnerabilities");
    let p1 = driver.wait_for_stdout_contains_from(0, "code-audit", Duration::from_secs(10));
    let p2 = driver.wait_for_stdout_contains_from(p1, "Audit report:", Duration::from_secs(10));

    // 2. # untrusted note writes to MEMORY.md without prompt leak
    driver.send_line("# UNTRUSTED_S2_MEMORY_PIN");
    let _ = driver.wait_for_file(".qioqio/MEMORY.md", Duration::from_secs(5));
    let p3 = driver.wait_for_stdout_contains_from(p2, "untrusted", Duration::from_secs(5));

    // 3. /seed login.har writes core:auth_seeds & masks secrets
    driver.send_line("/seed login.har");
    let p4 = driver.wait_for_stdout_contains_from(p3, "core:auth_seeds", Duration::from_secs(5));

    // 4. Undo back to writable software-dev before Plan Mode -> /approve write check
    driver.send_line("/undo");
    let p5 = driver.wait_for_stdout_contains_from(p4, "software-dev", Duration::from_secs(5));

    // 5. /plan blocks write -> /approve unlocks write
    driver.send_line("/plan");
    let p6 = driver.wait_for_stdout_contains_from(p5, "Plan Mode", Duration::from_secs(5));
    driver.send_line("draft remediation plan");
    let p7 = driver.wait_for_stdout_contains_from(p6, "Plan:", Duration::from_secs(10));

    driver.send_line("/approve");
    let p8 = driver.wait_for_stdout_contains_from(p7, "core:plan", Duration::from_secs(5));
    driver.send_line("apply remediation");
    let _ = driver.wait_for_stdout_contains_from(p8, "Remediation patch applied.", Duration::from_secs(10));

    driver.send_line("/quit");
    let out = driver.wait_with_timeout(Duration::from_secs(15));
    assert!(out.success, "piped plain failed:\n{}\n{}", out.stdout, out.stderr);
    assert!(!out.stdout.contains(raw_cookie), "stdout leaked cookie");
    assert!(!out.stdout.contains(raw_bearer), "stdout leaked bearer");

    assert!(!dir.exists("s2_blocked.txt"));
    assert_eq!(dir.read_file("s2_approved.txt"), "AUDIT_PATCH_APPLIED\n");
    assert!(dir.read_file(".qioqio/MEMORY.md").contains("UNTRUSTED_S2_MEMORY_PIN"));

    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert_prefix_hash_stable(&events);
    let log_raw = std::fs::read_to_string(sess.join("events.jsonl")).expect("read events");
    assert!(!log_raw.contains(raw_cookie), "events.jsonl leaked cookie");
    assert!(!log_raw.contains(raw_bearer), "events.jsonl leaked bearer");
    assert!(!log_raw.contains("UNTRUSTED_S2_MEMORY_PIN"), "untrusted memory leaked into events.jsonl");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t4_s3_swarm_hud_incident_response_tui() {
    let dir = TestDir::new("s3_swarm_incident");
    dir.write_file("src/lib.rs", "pub fn verify_session_sig() -> bool { true }\n");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Inspected src/lib.rs.")
        .write_to(&dir, "mock.json");

    let hook = Arc::new(RecordingBackendHook::default());
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn_with_options(
        cfg,
        ControllerSpawnOptions {
            backend_hook: Arc::clone(&hook) as Arc<_>,
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn");

    let mut state = isolated_tui_state(&dir, Locale::EnUs);
    drain_events_to_tui(&mut ev_rx, &mut state);

    // 1. /team audit-wolfpack
    execute_slash_command(
        SlashCommand::Team(Some("audit-wolfpack".to_owned())),
        &ctrl,
    )
    .await
    .expect("/team audit-wolfpack");
    drain_events_to_tui(&mut ev_rx, &mut state);

    // 2. Tab focuses coordinator, then /focus auditor focuses auditor
    let tab_act = handle_key_event(&mut state, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(tab_act, TuiAction::FocusHud(Some("coordinator".to_owned())));
    dispatch_tui_action(tab_act, &mut state, &ctrl, &mut ev_rx).await;

    execute_slash_command(SlashCommand::Focus(Some("auditor".to_owned())), &ctrl)
        .await
        .expect("/focus auditor");
    drain_events_to_tui(&mut ev_rx, &mut state);
    assert_eq!(state.hud.focused_name(), "auditor");

    // 3. @auditor steering vs @src/lib.rs file attachment
    ctrl.submit_input("@auditor trace token leak")
        .await
        .expect("@auditor");
    let _ = collect_until_idle_into_tui(&mut ev_rx, &mut state, 10).await;

    ctrl.submit_input("@src/lib.rs inspect signature check")
        .await
        .expect("@src/lib.rs");
    let _ = collect_until_idle_into_tui(&mut ev_rx, &mut state, 10).await;

    // 4. /kill verifier, /retest auditor, /graph, /detach
    execute_slash_command(SlashCommand::Kill("verifier".to_owned()), &ctrl)
        .await
        .expect("/kill verifier");
    execute_slash_command(SlashCommand::Retest(Some("auditor".to_owned())), &ctrl)
        .await
        .expect("/retest auditor");
    let SlashOutcome::Output(graph_out) = execute_slash_command(SlashCommand::Graph, &ctrl)
        .await
        .expect("/graph")
    else {
        panic!("expected Output");
    };
    state.push_system_notice(graph_out);
    execute_slash_command(SlashCommand::Detach, &ctrl)
        .await
        .expect("/detach");
    drain_events_to_tui(&mut ev_rx, &mut state);

    let frame = render_tui_frame(&mut state, 120, 32);
    assert!(frame.contains("[Focus: auditor]"), "{frame}");
    assert!(frame.contains("code-audit"), "{frame}");
    assert!(frame.contains("aborted"), "{frame}");
    assert!(frame.contains("@auditor trace token leak"), "{frame}");
    assert!(frame.contains("Swarm Graph"), "{frame}");

    let calls = hook.snapshot();
    assert!(calls.contains(&"team:audit-wolfpack".to_owned()));
    assert!(calls.contains(&"steer:auditor:trace token leak".to_owned()));
    assert!(calls.contains(&"kill:verifier".to_owned()));
    assert!(calls.contains(&"retest:auditor".to_owned()));
    assert!(calls.contains(&"graph".to_owned()));
    assert!(calls.contains(&"detach".to_owned()));

    ctrl.shutdown().await.expect("shutdown");
}
