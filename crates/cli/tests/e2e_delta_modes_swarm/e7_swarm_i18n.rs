use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::backend_hook::TeamPreset;
use qioqio_cli::interactive::controller::{
    ControllerEvent, ControllerSpawnOptions, InteractiveSessionController, TranscriptEntry,
    TranscriptKind,
};
use qioqio_cli::interactive::mode_switch::{InteractionMode, Turn05Banner};
use qioqio_cli::interactive::palette::build_command_palette_items;
use qioqio_cli::interactive::plain::{PlainInputDriver, run_plain_with_driver};
use qioqio_cli::interactive::settings::SettingScope;
use qioqio_cli::interactive::slash::{
    SLASH_COMMANDS, SlashCommand, SlashOutcome, execute_slash_command, format_help_text_for,
    parse_slash_command_localized,
};
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};
use qioqio_profiles::UserAuxConfig;
use serde_json::{Value, json};

use crate::common::{MockScriptBuilder, TestDir, count_payload_type, read_events_jsonl};
use crate::helpers::{
    RecordingBackendHook, ScriptedPlainReader, collect_until_idle, dispatch_tui_action,
    drain_events_to_tui, isolated_controller_config, isolated_tui_state, load_local_dev_profile,
    render_tui_frame,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e7_tui_tab_and_slash_focus_switches_stream() {
    let dir = TestDir::new("e7_t1_focus");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile.clone(), None, Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let mut state = isolated_tui_state(&dir, Locale::EnUs);
    drain_events_to_tui(&mut ev_rx, &mut state);

    execute_slash_command(SlashCommand::Team(Some("dev-squad".to_owned())), &ctrl)
        .await
        .expect("/team dev-squad");
    drain_events_to_tui(&mut ev_rx, &mut state);

    state.push_entry(TranscriptEntry {
        event_id: None,
        timestamp: String::new(),
        agent_id: "architect".to_owned(),
        kind: TranscriptKind::Assistant {
            model: "mock-model".to_owned(),
            reasoning: None,
        },
        content: "ARCH_ONLY_OUTPUT".to_owned(),
    });
    state.push_entry(TranscriptEntry {
        event_id: None,
        timestamp: String::new(),
        agent_id: "worker".to_owned(),
        kind: TranscriptKind::Assistant {
            model: "mock-model".to_owned(),
            reasoning: None,
        },
        content: "WORKER_ONLY_OUTPUT".to_owned(),
    });
    state.push_entry(TranscriptEntry {
        event_id: None,
        timestamp: String::new(),
        agent_id: "reviewer".to_owned(),
        kind: TranscriptKind::Assistant {
            model: "mock-model".to_owned(),
            reasoning: None,
        },
        content: "REVIEWER_ONLY_OUTPUT".to_owned(),
    });

    // Tab 1 -> architect, Tab 2 -> worker
    let a1 = handle_key_event(&mut state, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(a1, TuiAction::FocusHud(Some("architect".to_owned())));
    dispatch_tui_action(a1, &mut state, &ctrl, &mut ev_rx).await;

    let a2 = handle_key_event(&mut state, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(a2, TuiAction::FocusHud(Some("worker".to_owned())));
    dispatch_tui_action(a2, &mut state, &ctrl, &mut ev_rx).await;

    let frame_worker = render_tui_frame(&mut state, 120, 32);
    assert!(frame_worker.contains("[Focus: worker]"), "{frame_worker}");
    assert!(frame_worker.contains("WORKER_ONLY_OUTPUT"), "{frame_worker}");
    assert!(!frame_worker.contains("ARCH_ONLY_OUTPUT"), "{frame_worker}");

    // /focus reviewer then /focus main via slash
    let SlashOutcome::Output(f_rev) =
        execute_slash_command(SlashCommand::Focus(Some("reviewer".to_owned())), &ctrl)
            .await
            .expect("/focus reviewer")
    else {
        panic!("expected Output");
    };
    assert!(f_rev.contains("reviewer"));
    drain_events_to_tui(&mut ev_rx, &mut state);
    let frame_rev = render_tui_frame(&mut state, 120, 32);
    assert!(frame_rev.contains("[Focus: reviewer]"), "{frame_rev}");
    assert!(frame_rev.contains("REVIEWER_ONLY_OUTPUT"), "{frame_rev}");
    assert!(!frame_rev.contains("WORKER_ONLY_OUTPUT"), "{frame_rev}");

    let SlashOutcome::Output(f_main) =
        execute_slash_command(SlashCommand::Focus(Some("main".to_owned())), &ctrl)
            .await
            .expect("/focus main")
    else {
        panic!("expected Output");
    };
    assert!(f_main.contains("main"));
    drain_events_to_tui(&mut ev_rx, &mut state);
    assert_eq!(state.hud.focused_name(), "main");
    ctrl.shutdown().await.expect("shutdown 1");

    // Plain REPL /focus parity
    let mut cfg2 = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    cfg2.session_dir = Some(dir.child("sess_plain"));
    let (ctrl2, ev_rx2, hitl2) = InteractiveSessionController::spawn(cfg2)
        .await
        .expect("spawn 2");
    let reader =
        ScriptedPlainReader::from_lines(&["/team dev-squad", "/focus worker", "/focus main", "/quit"]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl2, ev_rx2, hitl2, driver, None, false)
        .await
        .expect("plain focus flow");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e7_at_agent_id_routes_steering_vs_at_file() {
    let dir = TestDir::new("e7_t1_at_steer");
    dir.write_file("src/lib.rs", "pub fn auth_entry_marker() {}\n");

    let mock = MockScriptBuilder::new()
        .push_text("worker", "Explained src/lib.rs.")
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

    execute_slash_command(SlashCommand::Team(Some("dev-squad".to_owned())), &ctrl)
        .await
        .expect("/team dev-squad");
    while ev_rx.try_recv().is_ok() {}

    // 1. @worker routes to SteeringMessage without triggering LLM turn or file attachment
    ctrl.submit_input("@worker inspect auth")
        .await
        .expect("submit @worker");
    let steer_evs = collect_until_idle(&mut ev_rx, 10).await;
    assert!(steer_evs.iter().any(|e| matches!(
        e,
        ControllerEvent::TranscriptAdded(TranscriptEntry {
            kind: TranscriptKind::Steering { source },
            content,
            ..
        }) if source == "user->worker" && content.contains("@worker inspect auth")
    )));
    assert!(
        hook.snapshot()
            .iter()
            .any(|c| c == "steer:worker:inspect auth"),
        "expected steer_agent call: {:?}",
        hook.snapshot()
    );
    let steering = ctrl.session().drain_steering().await.expect("drain steering");
    assert_eq!(steering.len(), 1);
    assert_eq!(steering[0].content, "@worker inspect auth");
    assert!(
        !ctrl.log_path().exists()
            || count_payload_type(&read_events_jsonl(ctrl.log_path()), "model_request") == 0,
        "@worker steering must NOT trigger an LLM model_request"
    );

    // 2. @src/lib.rs attaches workspace file and sends LLM request
    let hook_calls_before = hook.snapshot().len();
    ctrl.submit_input("@src/lib.rs explain")
        .await
        .expect("submit @src/lib.rs");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert_eq!(
        hook.snapshot().len(),
        hook_calls_before,
        "@src/lib.rs must NOT invoke steer_agent"
    );
    let events = read_events_jsonl(ctrl.log_path());
    assert_eq!(count_payload_type(&events, "model_request"), 1);
    let has_attached = events.iter().any(|ev| {
        ev.pointer("/payload/type").and_then(Value::as_str) == Some("user_input")
            && ev
                .pointer("/payload/content")
                .and_then(Value::as_str)
                .is_some_and(|c| {
                    c.contains("[Attached Workspace Files]") && c.contains("auth_entry_marker")
                })
    });
    assert!(has_attached, "expected @src/lib.rs file attachment in events");

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e7_team_presets_switch_offline() {
    let dir = TestDir::new("e7_t1_team_presets");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");
    while ev_rx.try_recv().is_ok() {}

    let cases = [
        (TeamPreset::DevSquad, InteractionMode::Normal),
        (
            TeamPreset::AuditWolfpack,
            InteractionMode::Scenario("code-audit".to_owned()),
        ),
        (
            TeamPreset::CtfStrike,
            InteractionMode::Scenario("pentest-ctf".to_owned()),
        ),
    ];

    for (preset, expected_mode) in cases {
        let SlashOutcome::Output(msg) =
            execute_slash_command(SlashCommand::Team(Some(preset.as_str().to_owned())), &ctrl)
                .await
                .expect("switch team")
        else {
            panic!("expected Output");
        };
        assert!(msg.contains(preset.as_str()), "got: {msg}");
        assert!(msg.contains(preset.scenario_id()), "got: {msg}");
        assert_eq!(ctrl.interaction_mode(), expected_mode);

        let bb = ctrl
            .blackboard()
            .read("swarm:team_preset")
            .await
            .expect("read bb")
            .expect("swarm:team_preset written");
        assert_eq!(bb.value["preset"], json!(preset.as_str()));
        assert_eq!(bb.value["scenario_id"], json!(preset.scenario_id()));

        let mut last_hud = None;
        while let Ok(ev) = ev_rx.try_recv() {
            if let ControllerEvent::HudUpdated(hud) = ev {
                last_hud = Some(hud);
            }
        }
        let hud = last_hud.unwrap_or_else(|| {
            panic!("expected HudUpdated after /team {}", preset.as_str())
        });
        let ids = hud.lane_role_ids();
        for role in preset.default_roles() {
            assert!(ids.contains(&(*role).to_owned()), "missing role {role} in {ids:?}");
        }
    }

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_e7_kill_retest_graph_detach_slash_commands() {
    let dir = TestDir::new("e7_t1_swarm_cmds");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    let (ctrl, mut ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    execute_slash_command(SlashCommand::Team(Some("dev-squad".to_owned())), &ctrl)
        .await
        .expect("/team dev-squad");
    while ev_rx.try_recv().is_ok() {}

    let SlashOutcome::Output(kill_msg) =
        execute_slash_command(SlashCommand::Kill("worker".to_owned()), &ctrl)
            .await
            .expect("/kill worker")
    else {
        panic!("expected Output");
    };
    assert!(kill_msg.contains("worker"));
    let killed_bb = ctrl
        .blackboard()
        .read("swarm:killed:worker")
        .await
        .expect("bb")
        .expect("swarm:killed:worker");
    assert_eq!(killed_bb.value["status"], json!("aborted"));

    let mut aborted_lane = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let ControllerEvent::HudUpdated(hud) = ev {
            aborted_lane = hud
                .lanes
                .iter()
                .any(|l| l.role_label.eq_ignore_ascii_case("worker") && l.status == "aborted");
        }
    }
    assert!(aborted_lane, "worker lane must be marked aborted in HUD");

    let SlashOutcome::Output(retest_msg) =
        execute_slash_command(SlashCommand::Retest(Some("worker".to_owned())), &ctrl)
            .await
            .expect("/retest worker")
    else {
        panic!("expected Output");
    };
    assert!(retest_msg.contains("worker"));
    assert!(ctrl.blackboard().read("swarm:retest").await.expect("bb").is_some());

    let SlashOutcome::Output(graph_msg) = execute_slash_command(SlashCommand::Graph, &ctrl)
        .await
        .expect("/graph")
    else {
        panic!("expected Output");
    };
    assert!(graph_msg.contains("Swarm Graph"), "{graph_msg}");
    assert!(graph_msg.contains("main -> ["), "{graph_msg}");
    assert!(graph_msg.contains("worker"), "{graph_msg}");

    let SlashOutcome::Output(detach_msg) = execute_slash_command(SlashCommand::Detach, &ctrl)
        .await
        .expect("/detach")
    else {
        panic!("expected Output");
    };
    assert!(detach_msg.contains("swarm:detached"), "{detach_msg}");
    let detach_bb = ctrl
        .blackboard()
        .read("swarm:detached")
        .await
        .expect("bb")
        .expect("swarm:detached");
    assert_eq!(detach_bb.value["mux_fallback"], json!(true));

    ctrl.shutdown().await.expect("shutdown");
}

#[test]
fn t1_e7_bilingual_slash_registration_and_i18n_parity() {
    let required_cmds = [
        "/history", "/seed", "/plan", "/approve", "/focus", "/kill", "/team", "/retest",
        "/graph", "/detach", "/mode", "/undo",
    ];
    for cmd in required_cmds {
        assert!(
            SLASH_COMMANDS.iter().any(|spec| spec.name == cmd),
            "missing '{cmd}' in SLASH_COMMANDS"
        );
    }

    let profile = qioqio_profiles::ProfileConfig::default();
    let aux = UserAuxConfig::default();
    let zh_items = build_command_palette_items(&profile, &aux, SettingScope::Session, Locale::ZhCn);
    for cmd in required_cmds {
        let item = zh_items
            .iter()
            .find(|it| it.slash_alias.as_deref() == Some(cmd))
            .unwrap_or_else(|| panic!("missing '{cmd}' in PaletteWidget items"));
        assert!(item.label_zh.starts_with(cmd), "slash name must stay English: {}", item.label_zh);
        assert!(!item.desc(Locale::EnUs).trim().is_empty());
        assert!(!item.desc(Locale::ZhCn).trim().is_empty());
    }

    let help_en = format_help_text_for(Locale::EnUs);
    let help_zh = format_help_text_for(Locale::ZhCn);
    for cmd in required_cmds {
        assert!(help_en.contains(cmd), "EN /help missing {cmd}");
        assert!(help_zh.contains(cmd), "ZH /help missing {cmd}");
    }

    let parse_inputs = [
        ("/history oauth", SlashCommand::History(Some("oauth".to_owned()))),
        ("/seed login.har", SlashCommand::Seed("login.har".to_owned())),
        ("/plan on", SlashCommand::Plan(Some("on".to_owned()))),
        ("/approve", SlashCommand::Approve),
        ("/focus worker", SlashCommand::Focus(Some("worker".to_owned()))),
        ("/kill worker", SlashCommand::Kill("worker".to_owned())),
        ("/team dev-squad", SlashCommand::Team(Some("dev-squad".to_owned()))),
        ("/retest worker", SlashCommand::Retest(Some("worker".to_owned()))),
        ("/graph", SlashCommand::Graph),
        ("/detach", SlashCommand::Detach),
        ("/mode plan", SlashCommand::Mode(Some("plan".to_owned()))),
        ("/undo", SlashCommand::Undo),
    ];
    for (raw, expected) in parse_inputs {
        assert_eq!(
            parse_slash_command_localized(raw, Locale::EnUs).expect("parse EN"),
            Some(expected.clone())
        );
        assert_eq!(
            parse_slash_command_localized(raw, Locale::ZhCn).expect("parse ZH"),
            Some(expected)
        );
    }

    let delta_keys = [
        TextKey::CmdHistory,
        TextKey::CmdSeed,
        TextKey::CmdPlan,
        TextKey::CmdApprove,
        TextKey::CmdFocus,
        TextKey::CmdKill,
        TextKey::CmdTeam,
        TextKey::CmdRetest,
        TextKey::CmdGraph,
        TextKey::CmdDetach,
        TextKey::CmdMode,
        TextKey::CmdUndo,
        TextKey::PaletteTitleHistory,
        TextKey::DoctorAuditChainHeader,
        TextKey::DoctorTerminalMuxHeader,
        TextKey::DoctorTmuxMissingFallback,
        TextKey::MemorySavedToastFmt,
        TextKey::MemoryOverflowRejectedFmt,
        TextKey::Turn05BannerFmt,
        TextKey::Turn05PlainBannerFmt,
        TextKey::Turn05UndoneFmt,
        TextKey::PlanModeEnabled,
        TextKey::PlanApprovedFmt,
        TextKey::FocusSwitchedFmt,
        TextKey::FocusUnknownAgentErrFmt,
        TextKey::HudFocusedTagPrefix,
        TextKey::KillMainRejectedErr,
        TextKey::SteerUnknownTargetErrFmt,
    ];
    for key in delta_keys {
        let en = tr(Locale::EnUs, key);
        let zh = tr(Locale::ZhCn, key);
        assert!(!en.trim().is_empty(), "empty EnUs for {key:?}");
        assert!(!zh.trim().is_empty(), "empty ZhCn for {key:?}");
        assert_ne!(en, zh, "expected distinct translation for {key:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e7_at_unknown_agent_vs_nonexistent_file() {
    let dir = TestDir::new("e7_t2_at_unknown");
    let mock = MockScriptBuilder::new()
        .push_text("worker", "Processed normal prompt for missing path.")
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

    // 1. @ghost_agent hello -> diagnostic ErrorNotice, no steering, no LLM turn
    ctrl.submit_input("@ghost_agent hello")
        .await
        .expect("submit @ghost_agent");
    let evs = collect_until_idle(&mut ev_rx, 10).await;
    assert!(evs.iter().any(|e| matches!(
        e,
        ControllerEvent::ErrorNotice(msg) if msg.contains("ghost_agent") && msg.contains("@path/to/file")
    )));
    assert!(hook.snapshot().is_empty());
    assert!(
        !ctrl.log_path().exists()
            || count_payload_type(&read_events_jsonl(ctrl.log_path()), "model_request") == 0
    );

    // 2. @missing/file.rs -> contains '/', not routed to agent steering
    ctrl.submit_input("@missing/file.rs explain")
        .await
        .expect("submit @missing/file.rs");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert!(hook.snapshot().is_empty(), "must not steer @missing/file.rs");
    assert_eq!(
        count_payload_type(&read_events_jsonl(ctrl.log_path()), "model_request"),
        1
    );

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e7_agent_id_takes_priority_over_same_named_file() {
    let dir = TestDir::new("e7_t2_at_priority");
    dir.write_file("worker", "DISK_FILE_WORKER_CONTENT\n");

    let mock = MockScriptBuilder::new()
        .push_text("worker", "Attached ./worker file.")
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

    execute_slash_command(SlashCommand::Team(Some("dev-squad".to_owned())), &ctrl)
        .await
        .expect("/team dev-squad");
    while ev_rx.try_recv().is_ok() {}

    // @worker must steer active agent 'worker' even though file ./worker exists
    ctrl.submit_input("@worker status")
        .await
        .expect("submit @worker");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    assert!(hook.snapshot().iter().any(|c| c == "steer:worker:status"));
    let steering = ctrl.session().drain_steering().await.expect("drain");
    assert_eq!(steering.len(), 1);
    assert!(
        !ctrl.log_path().exists()
            || count_payload_type(&read_events_jsonl(ctrl.log_path()), "model_request") == 0
    );

    // Explicit @./worker path must attach the workspace file instead of steering
    ctrl.submit_input("@./worker summarize")
        .await
        .expect("submit @./worker");
    let _ = collect_until_idle(&mut ev_rx, 10).await;
    let events = read_events_jsonl(ctrl.log_path());
    assert_eq!(count_payload_type(&events, "model_request"), 1);
    assert!(events.iter().any(|ev| {
        ev.pointer("/payload/type").and_then(Value::as_str) == Some("user_input")
            && ev
                .pointer("/payload/content")
                .and_then(Value::as_str)
                .is_some_and(|c| c.contains("DISK_FILE_WORKER_CONTENT"))
    }));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e7_focus_unknown_agent_and_kill_main_rejected() {
    let dir = TestDir::new("e7_t2_focus_kill");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    let (ctrl, _ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let focus_err = execute_slash_command(SlashCommand::Focus(Some("unknown_lane".to_owned())), &ctrl)
        .await
        .expect_err("focus unknown_lane must error");
    let ferr = focus_err.to_string();
    assert!(ferr.contains("unknown_lane") && ferr.contains("main"), "{ferr}");

    let kill_err = execute_slash_command(SlashCommand::Kill("main".to_owned()), &ctrl)
        .await
        .expect_err("kill main must error");
    assert_eq!(
        kill_err.to_string(),
        tr(Locale::EnUs, TextKey::KillMainRejectedErr)
    );

    let kill_upper_err = execute_slash_command(SlashCommand::Kill("MAIN".to_owned()), &ctrl)
        .await
        .expect_err("kill MAIN must error");
    assert_eq!(
        kill_upper_err.to_string(),
        tr(Locale::EnUs, TextKey::KillMainRejectedErr)
    );

    // Session remains healthy after rejected commands
    let SlashOutcome::Output(graph) = execute_slash_command(SlashCommand::Graph, &ctrl)
        .await
        .expect("/graph still works")
    else {
        panic!("expected Output");
    };
    assert!(graph.contains("Swarm Graph"));
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_e7_invalid_team_preset_rejected() {
    let dir = TestDir::new("e7_t2_invalid_team");
    let profile = load_local_dev_profile(&dir);
    let cfg = isolated_controller_config(&dir, profile, None, Locale::EnUs);
    let (ctrl, _ev_rx, _hitl) = InteractiveSessionController::spawn(cfg)
        .await
        .expect("spawn");

    let err = execute_slash_command(SlashCommand::Team(Some("unknown-squad".to_owned())), &ctrl)
        .await
        .expect_err("invalid team preset must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("dev-squad") && msg.contains("audit-wolfpack") && msg.contains("ctf-strike"),
        "expected preset list in error: {msg}"
    );

    let SlashOutcome::Output(usage) = execute_slash_command(SlashCommand::Team(None), &ctrl)
        .await
        .expect("/team usage")
    else {
        panic!("expected Output");
    };
    assert!(usage.contains("dev-squad|audit-wolfpack|ctf-strike"), "{usage}");

    ctrl.shutdown().await.expect("shutdown");
}

#[test]
fn t2_e7_responsive_tui_collapse_80x24_with_hud_and_banner() {
    let dir = TestDir::new("e7_t2_responsive");
    let mut state = isolated_tui_state(&dir, Locale::EnUs);
    state.set_hud_enabled(true);
    state.update_swarm_hud(|hud| {
        hud.set_lane("Planner", "done");
        hud.set_lane("Worker", "running");
        hud.set_lane("Reviewer", "pending");
    });
    state.interaction_mode = InteractionMode::PlanMode;
    state.plan_mode_active = true;
    state.turn05_banner = Some(Turn05Banner {
        from_scenario: "software-dev".to_owned(),
        to_scenario: "code-audit".to_owned(),
        previous_mode: InteractionMode::Normal,
    });
    state.push_system_notice("RESPONSIVE_TRANSCRIPT_LINE");

    assert!(state.is_hud_visible(120));
    let wide = render_tui_frame(&mut state, 120, 32);
    assert!(wide.contains("HUD"), "expected HUD at 120x32:\n{wide}");
    assert!(wide.contains("⚡"), "expected Turn-0.5 banner at 120x32:\n{wide}");
    assert!(wide.contains("Plan Mode (RO)"), "expected Plan Mode capsule at 120x32:\n{wide}");
    assert!(wide.contains("[Focus: main]"), "{wide}");
    assert!(wide.contains("RESPONSIVE_TRANSCRIPT_LINE"), "{wide}");

    assert!(!state.is_hud_visible(80), "HUD must auto-collapse below 85 cols");
    let narrow = render_tui_frame(&mut state, 80, 24);
    assert!(narrow.contains("⚡"), "expected Turn-0.5 banner at 80x24:\n{narrow}");
    assert!(narrow.contains("[Plan (RO)]"), "expected compact Plan capsule at 80x24:\n{narrow}");
    assert!(narrow.contains("[Focus: main]"), "{narrow}");
    assert!(narrow.contains("RESPONSIVE_TRANSCRIPT_LINE"), "{narrow}");
}
