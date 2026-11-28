use std::fs;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::controller::{
    ControllerConfig, ControllerSpawnOptions, InteractiveSessionController, RunUiState,
};
use qioqio_cli::interactive::mode_switch::{
    InteractionMode, is_project_profile_corrupt, read_project_default_scenario,
};
use qioqio_cli::interactive::plain::{PlainInputDriver, run_plain_with_driver};
use qioqio_cli::interactive::plan_lease::{CORE_PLAN_BLACKBOARD_KEY, PLAN_MODE_EXCLUDED_TOOLS};
use qioqio_cli::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use serde_json::{Value, json};

use crate::common::{
    HarnessCmd, MockScriptBuilder, TestDir, read_events_jsonl, tool_call,
};
use crate::helpers::{
    ScriptedPlainReader, collect_until_idle, count_hook_blocks, dispatch_tui_action,
    drain_events_to_tui, isolated_controller_config, isolated_tui_state, load_local_dev_profile,
    render_tui_frame,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e5_tui_shift_tab_cycles_modes() {
    let dir = TestDir::new("e5_t1_shift_tab");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn controller");

    let mut state = isolated_tui_state(&dir, Locale::EnUs);
    drain_events_to_tui(&mut ev_rx, &mut state);

    let frame0 = render_tui_frame(&mut state, 120, 32);
    assert!(
        frame0.contains("[Mode: Normal · Shift+Tab]"),
        "expected Normal capsule in wide TUI:\n{frame0}"
    );
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);

    let expected = [
        (
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
            InteractionMode::PlanMode,
            "[Mode: Plan Mode (RO) · /approve | Shift+Tab]",
        ),
        (
            KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT),
            InteractionMode::Scenario("software-dev".to_owned()),
            "[Mode: software-dev · Shift+Tab]",
        ),
        (
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
            InteractionMode::Scenario("code-audit".to_owned()),
            "[Mode: code-audit · Shift+Tab]",
        ),
        (
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
            InteractionMode::Scenario("pentest-ctf".to_owned()),
            "[Mode: pentest-ctf · Shift+Tab]",
        ),
        (
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
            InteractionMode::Scenario("general-collab-proposal".to_owned()),
            "[Mode: general-collab-proposal · Shift+Tab]",
        ),
        (
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
            InteractionMode::Normal,
            "[Mode: Normal · Shift+Tab]",
        ),
    ];

    for (key, expected_mode, capsule) in expected {
        let action = handle_key_event(&mut state, key);
        assert_eq!(action, TuiAction::SwitchMode(expected_mode.clone()));
        dispatch_tui_action(action, &mut state, &ctrl, &mut ev_rx).await;
        assert_eq!(ctrl.interaction_mode(), expected_mode);
        let frame = render_tui_frame(&mut state, 120, 32);
        assert!(
            frame.contains(capsule),
            "expected capsule '{capsule}' for {expected_mode:?}:\n{frame}"
        );
    }

    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e5_plan_mode_blocks_write_tool_saves_core_plan() {
    let dir = TestDir::new("e5_t1_plan_block");
    dir.write_file("src_info.txt", "AUTH_SPEC_READ_OK\n");

    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "inspect and attempt write",
            vec![
                tool_call("c_read", "read", json!({ "path": "src_info.txt" })),
                tool_call(
                    "c_write",
                    "write",
                    json!({ "path": "blocked_in_plan.txt", "content": "should_not_exist" }),
                ),
            ],
        )
        .push_text(
            "worker",
            "Plan:\n1. Read src_info.txt\n2. Await /approve before writing",
        )
        .write_to(&dir, "mock.json");

    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let SlashOutcome::Output(plan_msg) = execute_slash_command(SlashCommand::Plan(None), &ctrl)
        .await
        .expect("/plan")
    else {
        panic!("expected SlashOutcome::Output");
    };
    assert!(plan_msg.contains("Plan Mode"));
    assert!(ctrl.is_plan_mode());

    ctrl.submit_input("inspect src_info.txt and plan")
        .await
        .expect("submit plan turn");
    let _ = collect_until_idle(&mut ev_rx, 10).await;

    assert!(
        !dir.exists("blocked_in_plan.txt"),
        "write tool must be blocked in Plan Mode"
    );

    let events = read_events_jsonl(ctrl.log_path());
    assert!(
        count_hook_blocks(&events, "cli_plan_mode") >= 1,
        "expected cli_plan_mode block decision in events.jsonl"
    );
    let req = events
        .iter()
        .find(|ev| ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .expect("model_request event");
    let visible = req
        .pointer("/payload/visible_tools")
        .and_then(Value::as_array)
        .expect("visible_tools array");
    for excluded in PLAN_MODE_EXCLUDED_TOOLS {
        assert!(
            !visible.iter().any(|v| v.as_str() == Some(*excluded)),
            "tool '{excluded}' must be masked from visible_tools in Plan Mode: {visible:?}"
        );
    }
    assert!(
        visible.iter().any(|v| v.as_str() == Some("read")),
        "read-only tool 'read' must remain visible in Plan Mode: {visible:?}"
    );

    let plan_entry = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("read core:plan")
        .expect("core:plan must be persisted");
    assert_eq!(plan_entry.value["approved"], json!(false));
    assert_eq!(plan_entry.value["status"], json!("pending_approval"));
    assert!(
        plan_entry.value["plan"]
            .as_str()
            .is_some_and(|p| p.contains("Await /approve")),
        "core:plan content mismatch: {:?}",
        plan_entry.value
    );

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e5_approve_unlocks_write_execution() {
    let dir = TestDir::new("e5_t1_approve");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "blocked write",
            vec![tool_call(
                "c1",
                "write",
                json!({ "path": "pre_approve.txt", "content": "nope" }),
            )],
        )
        .push_text("worker", "Plan:\n1. Create approved_out.txt")
        .push_tool_calls(
            "worker",
            "write after approve",
            vec![tool_call(
                "c2",
                "write",
                json!({ "path": "approved_out.txt", "content": "APPROVED_WRITE_OK\n" }),
            )],
        )
        .push_text("worker", "Done writing approved_out.txt")
        .write_to(&dir, "mock.json");

    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    execute_slash_command(SlashCommand::Plan(Some("on".to_owned())), &ctrl)
        .await
        .expect("/plan on");
    ctrl.submit_input("propose plan").await.expect("turn 1");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert!(!dir.exists("pre_approve.txt"));

    let SlashOutcome::Output(app_msg) = execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("/approve")
    else {
        panic!("expected Output");
    };
    assert!(app_msg.contains("/approve"));
    assert!(!ctrl.is_plan_mode());

    let approved = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("read")
        .expect("core:plan");
    assert_eq!(approved.value["approved"], json!(true));
    assert_eq!(approved.value["status"], json!("approved"));

    ctrl.submit_input("execute approved write")
        .await
        .expect("turn 2");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert_eq!(dir.read_file("approved_out.txt"), "APPROVED_WRITE_OK\n");

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e5_project_dir_default_persists_profile_toml() {
    let dir = TestDir::new("e5_t1_proj_toml");
    let profile = load_local_dev_profile(&dir);

    let (ctrl1, _rx1, _) = InteractiveSessionController::spawn(isolated_controller_config(
        &dir,
        profile.clone(),
        None,
        Locale::EnUs,
    ))
    .await
    .expect("spawn 1");

    // Entering PlanMode must NOT overwrite .qioqio/profile.toml default_scenario
    execute_slash_command(SlashCommand::Mode(Some("plan".to_owned())), &ctrl1)
        .await
        .expect("plan mode");
    assert_eq!(read_project_default_scenario(dir.path()), None);

    // Switching to code-audit persists [ux].default_scenario = "code-audit"
    execute_slash_command(SlashCommand::Mode(Some("code-audit".to_owned())), &ctrl1)
        .await
        .expect("code-audit mode");
    assert!(dir.exists(".qioqio/profile.toml"));
    assert_eq!(
        read_project_default_scenario(dir.path()).as_deref(),
        Some("code-audit")
    );
    ctrl1.shutdown().await.expect("shutdown 1");

    // Fresh session in same workdir with explicit_profile=false restores code-audit
    let mut cfg2 = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    cfg2.session_dir = Some(dir.child("sess2"));
    let (ctrl2, _rx2, _) = InteractiveSessionController::spawn_with_options(
        cfg2,
        ControllerSpawnOptions::default(),
    )
    .await
    .expect("spawn 2");
    assert_eq!(
        ctrl2.interaction_mode(),
        InteractionMode::Scenario("code-audit".to_owned())
    );
    ctrl2.shutdown().await.expect("shutdown 2");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e5_plain_plan_and_approve_flow() {
    let dir = TestDir::new("e5_t1_plain_flow");
    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "blocked write",
            vec![tool_call(
                "p1",
                "write",
                json!({ "path": "plain_blocked.txt", "content": "nope" }),
            )],
        )
        .push_text("worker", "Plain Plan:\n1. Write plain_ok.txt")
        .push_tool_calls(
            "worker",
            "execute write",
            vec![tool_call(
                "p2",
                "write",
                json!({ "path": "plain_ok.txt", "content": "PLAIN_UNLOCKED\n" }),
            )],
        )
        .push_text("worker", "Plain write complete.")
        .write_to(&dir, "mock.json");

    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let reader = ScriptedPlainReader::from_lines(&[
        "/plan",
        "draft plain plan",
        "/approve",
        "execute plain write",
        "/quit",
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl.clone(), ev_rx, hitl_rx, driver, None, false)
        .await
        .expect("run_plain_with_driver");

    assert!(!dir.exists("plain_blocked.txt"));
    assert_eq!(dir.read_file("plain_ok.txt"), "PLAIN_UNLOCKED\n");
    let plan = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("read")
        .expect("core:plan");
    assert_eq!(plan.value["approved"], json!(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e5_plan_mode_blocks_bash_and_apply_patch() {
    let dir = TestDir::new("e5_t2_bash_patch");
    dir.write_file("target.txt", "original_line\n");
    let patch = "--- a/target.txt\n+++ b/target.txt\n@@ -1 +1 @@\n-original_line\n+mutated_line\n";

    let mock = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "try patch and bash",
            vec![
                tool_call("c_patch", "apply_patch", json!({ "patch": patch })),
                tool_call(
                    "c_bash",
                    "bash_pty",
                    json!({ "command": "touch should_not_be_created.txt" }),
                ),
            ],
        )
        .push_text("worker", "Plan only, no mutations executed.")
        .write_to(&dir, "mock.json");

    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    execute_slash_command(SlashCommand::Plan(Some("on".to_owned())), &ctrl)
        .await
        .expect("/plan on");
    ctrl.submit_input("attempt patch and bash in plan mode")
        .await
        .expect("submit");
    let _ = collect_until_idle(&mut ev_rx, 10).await;

    assert_eq!(dir.read_file("target.txt"), "original_line\n");
    assert!(!dir.exists("should_not_be_created.txt"));

    let events = read_events_jsonl(ctrl.log_path());
    let blocked_reasons: Vec<String> = events
        .iter()
        .filter(|ev| {
            ev.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && ev.pointer("/payload/plugin_id").and_then(Value::as_str)
                    == Some("cli_plan_mode")
                && ev.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
        })
        .filter_map(|ev| {
            ev.pointer("/payload/reason")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert!(
        blocked_reasons.iter().any(|r| r.contains("apply_patch")),
        "expected apply_patch block decision: {blocked_reasons:?}"
    );
    assert!(
        blocked_reasons.iter().any(|r| r.contains("bash_pty")),
        "expected bash_pty block decision: {blocked_reasons:?}"
    );

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e5_approve_without_active_plan_safe() {
    let dir = TestDir::new("e5_t2_approve_empty");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    let (ctrl, _ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let SlashOutcome::Output(msg_en) = execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("approve empty EN")
    else {
        panic!("expected Output");
    };
    assert_eq!(msg_en, tr(Locale::EnUs, TextKey::PlanApproveNoPlanNote));
    assert!(!ctrl.is_plan_mode());
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);

    execute_slash_command(SlashCommand::Lang(Some("zh".to_owned())), &ctrl)
        .await
        .expect("switch zh");
    let SlashOutcome::Output(msg_zh) = execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("approve empty ZH")
    else {
        panic!("expected Output");
    };
    assert_eq!(msg_zh, tr(Locale::ZhCn, TextKey::PlanApproveNoPlanNote));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e5_double_approve_idempotent() {
    let dir = TestDir::new("e5_t2_double_approve");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Plan:\n1. Step A\n2. Step B")
        .write_to(&dir, "mock.json");

    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, Some(mock), Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    ctrl.submit_input("/plan prepare step A and B")
        .await
        .expect("inline /plan");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert!(ctrl.is_plan_mode());

    let SlashOutcome::Output(first) = execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("first approve")
    else {
        panic!("expected Output");
    };
    assert!(first.contains("Approved core:plan"), "got: {first}");
    assert!(!ctrl.is_plan_mode());

    let SlashOutcome::Output(second) = execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("second approve")
    else {
        panic!("expected Output");
    };
    assert!(second.contains("already approved"), "got: {second}");
    assert!(!ctrl.is_plan_mode());
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    let entry = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("read")
        .expect("core:plan");
    assert_eq!(entry.value["approved"], json!(true));
    ctrl.shutdown().await.expect("shutdown");
}

#[test]
fn t2_e5_shift_tab_wraps_and_respects_modal_priority() {
    let dir = TestDir::new("e5_t2_modal_prio");
    let mut state = isolated_tui_state(&dir, Locale::EnUs);

    // 1. Palette open -> BackTab must NOT mutate interaction_mode
    state.open_command_palette();
    assert!(state.is_palette_open());
    let act_pal = handle_key_event(&mut state, KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
    assert_ne!(act_pal, TuiAction::SwitchMode(InteractionMode::PlanMode));
    assert_eq!(state.interaction_mode, InteractionMode::Normal);
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!state.is_palette_open());

    // 2. Onboarding modal open -> BackTab must NOT mutate interaction_mode
    state.open_onboarding();
    assert!(state.onboarding.is_some());
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
    assert_eq!(state.interaction_mode, InteractionMode::Normal);
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(state.onboarding.is_none());

    // 3. Running turn -> BackTab rejected without switching mode
    state.run_state = RunUiState::Running;
    let act_run = handle_key_event(&mut state, KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
    assert_eq!(act_run, TuiAction::Redraw);
    assert_eq!(state.interaction_mode, InteractionMode::Normal);
    state.run_state = RunUiState::Idle;

    // 4. Full 6-step wrap cycle back to Normal
    for _ in 0..6 {
        let act = handle_key_event(&mut state, KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
        assert!(matches!(act, TuiAction::SwitchMode(_)));
    }
    assert_eq!(state.interaction_mode, InteractionMode::Normal);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e5_invalid_project_profile_toml_falls_back() {
    let dir = TestDir::new("e5_t2_corrupt_toml");
    dir.write_file(".qioqio/profile.toml", "[[[corrupt == toml\n");
    assert!(is_project_profile_corrupt(dir.path()));
    assert_eq!(read_project_default_scenario(dir.path()), None);

    // Subprocess plain boot must survive corrupt .qioqio/profile.toml and default to software-dev
    let out = HarnessCmd::new(&dir)
        .args(["chat", "--ui", "plain", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(dir.child("sub_sess"))
        .run_with_stdin(b"/mode status\n/quit\n");
    assert!(
        out.success,
        "subprocess chat failed with corrupt profile.toml: {}\n{}",
        out.stdout, out.stderr
    );
    assert!(
        out.stdout.contains("software-dev"),
        "expected fallback to software-dev:\n{}",
        out.stdout
    );

    // In-process controller also boots cleanly
    let profile = load_local_dev_profile(&dir);
    let mut cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    cfg.session_dir = Some(dir.child("ctrl_sess"));
    let (ctrl, _rx, _hitl) = InteractiveSessionController::spawn(ControllerConfig { ..cfg })
        .await
        .expect("spawn controller with corrupt profile.toml");
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);
    assert!(!fs::read_to_string(dir.child(".qioqio/profile.toml")).unwrap().is_empty());
    ctrl.shutdown().await.expect("shutdown");
}
