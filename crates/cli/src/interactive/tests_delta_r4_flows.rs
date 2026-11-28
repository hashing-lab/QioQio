use std::collections::VecDeque;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerCommand, ControllerConfig, ControllerEvent, ControllerSpawnOptions,
    InteractiveSessionController,
};
use crate::interactive::mode_switch::{
    InteractionMode, is_project_profile_corrupt, persist_project_default_scenario,
    read_project_default_scenario,
};
use crate::interactive::plain::{PlainInputDriver, PlainLineReader, run_plain_with_driver};
use crate::interactive::plan_lease::CORE_PLAN_BLACKBOARD_KEY;
use crate::interactive::slash::{
    SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command_localized,
};
use crate::interactive::tests::{
    TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script,
};
use crate::interactive::tests_delta_r4::RecordingHookLeasePlugin;

struct ScriptedPlainReader {
    responses: VecDeque<rustyline::Result<String>>,
}

impl ScriptedPlainReader {
    fn new(responses: Vec<rustyline::Result<String>>) -> Self {
        Self {
            responses: responses.into(),
        }
    }
}

impl PlainLineReader for ScriptedPlainReader {
    fn read_line(&mut self, _prompt: &str) -> rustyline::Result<String> {
        self.responses
            .pop_front()
            .unwrap_or(Err(rustyline::error::ReadlineError::Eof))
    }

    fn add_history(&mut self, _line: &str) {}
    fn clear_screen(&mut self) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_preference_persists_reloads_and_handles_corrupt_toml() {
    let ws = TempDirGuard::new("m4_proj_pref");
    let profile = load_local_test_profile(&[]);
    let (ctrl, _rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile: profile.clone(),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess1")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn 1");

    // Switching to PlanMode does NOT overwrite project default_scenario
    execute_slash_command(SlashCommand::Mode(Some("plan".to_owned())), &ctrl)
        .await
        .expect("plan mode");
    assert_eq!(read_project_default_scenario(ws.path()), None);

    // Switching to code-audit persists [ux].default_scenario = "code-audit"
    execute_slash_command(SlashCommand::Mode(Some("code-audit".to_owned())), &ctrl)
        .await
        .expect("code-audit mode");
    assert_eq!(
        read_project_default_scenario(ws.path()).as_deref(),
        Some("code-audit")
    );
    ctrl.shutdown().await.expect("shutdown 1");

    // New controller in same workdir restores code-audit when explicit_profile=false
    let (ctrl2, _rx2, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile: profile.clone(),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess2")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn 2");
    assert_eq!(
        ctrl2.interaction_mode(),
        InteractionMode::Scenario("code-audit".to_owned())
    );
    ctrl2.shutdown().await.expect("shutdown 2");

    // explicit_profile=true overrides persisted preference
    let (ctrl3, _rx3, _) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile: profile.clone(),
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess3")),
            resume: None,
            initial_prompt: None,
            mock_script: None,
            run_stop_without_writes: true,
            locale: Locale::EnUs,
            qioqio_home: Some(ws.path().join("qhome")),
        },
        ControllerSpawnOptions {
            explicit_profile: true,
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn 3");
    assert_eq!(ctrl3.interaction_mode(), InteractionMode::Normal);
    ctrl3.shutdown().await.expect("shutdown 3");

    // Corrupt .qioqio/profile.toml degrades gracefully without crashing
    persist_project_default_scenario(ws.path(), "pentest-ctf").expect("persist");
    std::fs::write(ws.path().join(".qioqio/profile.toml"), "[[[broken toml ===").expect("corrupt");
    assert!(is_project_profile_corrupt(ws.path()));
    assert_eq!(read_project_default_scenario(ws.path()), None);
    let (ctrl4, _rx4, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess4")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn 4 with corrupt profile.toml must not crash");
    assert_eq!(ctrl4.interaction_mode(), InteractionMode::Normal);
    ctrl4.shutdown().await.expect("shutdown 4");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn05_ctrl_z_shift_tab_plan_approve_and_lease_keep_prefix_guard_epoch_zero() {
    let ws = TempDirGuard::new("m4_kv_invariance");
    let profile = load_local_test_profile(&[]);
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
                        "content": "Architecture review findings completed.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 100, "output_tokens": 20, "cached_tokens": 0 }
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Restored software-dev turn 2 completed.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 110, "output_tokens": 20, "cached_tokens": 90 }
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Plan: 1. Add helper 2. Run checks",
                        "tool_calls": [],
                        "usage": { "input_tokens": 120, "output_tokens": 20, "cached_tokens": 100 }
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Approved turn 4 with lease completed.",
                        "tool_calls": [],
                        "usage": { "input_tokens": 130, "output_tokens": 20, "cached_tokens": 110 }
                    }
                }
            ]
        }),
    );

    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn");

    // 1. Turn-0.5 auto-switches to code-audit on CN read-only audit prompt before Turn 1
    ctrl.submit_input("请对当前仓库做只读分析与安全审查")
        .await
        .expect("turn 1");
    let ev1 = collect_until_idle(&mut event_rx, 10).await;
    assert!(
        ev1.iter().any(|e| matches!(
            e,
            ControllerEvent::Turn05AutoSwitched(Some(b)) if b.to_scenario == "code-audit"
        )),
        "expected Turn-0.5 banner for code-audit: {ev1:?}"
    );
    assert_eq!(
        ctrl.interaction_mode(),
        InteractionMode::Scenario("code-audit".to_owned())
    );
    assert_eq!(ctrl.prefix_guard_epochs().into_iter().max().unwrap_or(0), 0);

    // 2. Undo (Ctrl+Z / /undo) restores Normal ("software-dev") WITHOUT resetting PrefixStabilityGuard
    let SlashOutcome::Output(undo_out) = execute_slash_command(SlashCommand::Undo, &ctrl)
        .await
        .expect("undo")
    else {
        panic!("expected Output");
    };
    assert!(undo_out.contains("software-dev"));
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);
    assert_eq!(ctrl.prefix_guard_epochs().into_iter().max().unwrap_or(0), 0);

    // 3. Turn 2 runs on turn_index > 0 -> Turn-0.5 MUST NOT re-trigger even on an architecture prompt!
    ctrl.submit_input("请帮我做系统架构分析").await.expect("turn 2");
    let ev2 = collect_until_idle(&mut event_rx, 10).await;
    assert!(
        !ev2.iter()
            .any(|e| matches!(e, ControllerEvent::Turn05AutoSwitched(Some(_)))),
        "Turn-0.5 must never run when turn_index > 0"
    );
    assert_eq!(ctrl.interaction_mode(), InteractionMode::Normal);

    // 4. Shift+Tab (CycleMode) -> Plan Mode -> Turn 3 -> /approve -> Turn 4 with lease
    ctrl.send(ControllerCommand::CycleMode).expect("cycle to PlanMode");
    let SlashOutcome::Output(plan_status) =
        execute_slash_command(SlashCommand::Plan(Some("status".to_owned())), &ctrl)
            .await
            .expect("plan status")
    else {
        panic!("expected Output");
    };
    assert!(plan_status.contains("ON"), "plan_status={plan_status}");

    ctrl.submit_input("draft plan for helper").await.expect("turn 3");
    let _ = collect_until_idle(&mut event_rx, 10).await;
    assert!(ctrl.blackboard().read(CORE_PLAN_BLACKBOARD_KEY).await.unwrap().is_some());

    execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("approve");
    assert!(!ctrl.is_plan_mode());

    let hits = Arc::new(Mutex::new(Vec::new()));
    let before = Arc::new(AtomicUsize::new(0));
    ctrl.lease_manager()
        .attach_lease("turn4", 3, Arc::new(RecordingHookLeasePlugin::new(hits, before)))
        .await
        .expect("attach turn 4 lease");
    ctrl.submit_input("run turn 4").await.expect("turn 4");
    let _ = collect_until_idle(&mut event_rx, 10).await;
    assert!(ctrl.active_turn_leases().await.is_empty());

    // Verify zero PrefixStabilityGuard epoch bumps and zero prefix_mutation errors!
    let epochs = ctrl.prefix_guard_epochs();
    assert!(!epochs.is_empty());
    assert!(
        epochs.iter().all(|&e| e == 0),
        "expected all PrefixStabilityGuard epochs == 0, got {epochs:?}"
    );
    let all_events = ctrl.event_log().all_events().await.expect("events");
    let event_dump = format!("{all_events:?}");
    assert!(
        !event_dump.contains("prefix_mutation"),
        "unexpected prefix_mutation in event log"
    );

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_supports_plan_approve_mode_and_undo_end_to_end() {
    let ws = TempDirGuard::new("m4_plain_modes");
    let profile = load_local_test_profile(&[]);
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
                        "content": "Plain Plan: step 1",
                        "tool_calls": [],
                        "usage": { "input_tokens": 10, "output_tokens": 5, "cached_tokens": 0 }
                    }
                }
            ]
        }),
    );

    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn");

    assert!(parse_slash_command_localized("/mode code-audit", Locale::EnUs).is_ok());
    assert_eq!(
        parse_slash_command_localized("/undo", Locale::EnUs),
        Ok(Some(SlashCommand::Undo))
    );

    let reader = ScriptedPlainReader::new(vec![
        Ok("/mode next".to_owned()),
        Ok("/plan design plain module".to_owned()),
        Ok("/approve".to_owned()),
        Ok("/undo".to_owned()),
        Ok("/quit".to_owned()),
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, false)
        .await
        .expect("run plain");

    assert!(!ctrl.is_plan_mode());
    let plan = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("bb read")
        .expect("plan saved");
    assert_eq!(plan.value["approved"], json!(true));
}
