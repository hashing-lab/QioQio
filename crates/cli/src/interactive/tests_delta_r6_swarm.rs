use std::collections::VecDeque;
use std::sync::Arc;

use serde_json::json;

use super::tests::{TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script};
use super::tests_delta_r6::{RecordingBackendHook, ScriptedReader, mock_echo_turn};
use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{
    ControllerCommand, ControllerConfig, ControllerEvent, ControllerSpawnOptions,
    InteractiveSessionController,
};
use crate::interactive::palette::{PaletteAction, PaletteState, build_command_palette_items};
use crate::interactive::plain::{PlainInputDriver, run_plain_with_driver};
use crate::interactive::settings::SettingScope;
use crate::interactive::slash::{
    SLASH_COMMANDS, SlashCommand, SlashOutcome, execute_slash_command, format_help_text_for,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slash_team_focus_kill_retest_graph_detach_and_kv_epoch_invariance() {
    let ws = TempDirGuard::new("r6_slash_controls");
    let hook = Arc::new(RecordingBackendHook::default());
    let profile = load_local_test_profile(&[]);
    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile,
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess")),
            resume: None,
            initial_prompt: None,
            mock_script: None,
            run_stop_without_writes: true,
            locale: Locale::EnUs,
            qioqio_home: Some(ws.path().join("qhome")),
        },
        ControllerSpawnOptions {
            backend_hook: hook.clone(),
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn");

    // Prefix guard epoch starts at 0 and stays 0 across /team switches
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    // /focus unknown fails cleanly
    let unknown_err = execute_slash_command(SlashCommand::Focus(Some("phantom".to_owned())), &ctrl)
        .await
        .expect_err("unknown focus target must error");
    assert!(unknown_err.to_string().contains("phantom"));

    // /team invalid fails cleanly; valid /team updates HUD lanes & keeps prefix guard epoch == 0
    assert!(
        execute_slash_command(SlashCommand::Team(Some("no-such-team".to_owned())), &ctrl)
            .await
            .is_err()
    );
    let SlashOutcome::Output(team_out) =
        execute_slash_command(SlashCommand::Team(Some("audit-wolfpack".to_owned())), &ctrl)
            .await
            .expect("/team audit-wolfpack")
    else {
        panic!("expected Output");
    };
    assert!(team_out.contains("[custom-hook]") && team_out.contains("audit-wolfpack"));
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    // /focus auditor succeeds and updates HUD focused_lane; FocusHud command from TUI Tab syncs too
    let SlashOutcome::Output(focus_out) =
        execute_slash_command(SlashCommand::Focus(Some("auditor".to_owned())), &ctrl)
            .await
            .expect("/focus auditor")
    else {
        panic!("expected Output");
    };
    assert!(focus_out.contains("auditor"));

    ctrl.send(ControllerCommand::FocusHud(Some("verifier".to_owned())))
        .expect("send FocusHud");
    let SlashOutcome::Output(status_out) =
        execute_slash_command(SlashCommand::Focus(None), &ctrl)
            .await
            .expect("/focus status")
    else {
        panic!("expected Output");
    };
    assert!(status_out.contains("verifier"), "{status_out}");

    // /kill main is rejected both in controller and OfflineDefaultBackendHook
    let kill_main_err = execute_slash_command(SlashCommand::Kill("MAIN".to_owned()), &ctrl)
        .await
        .expect_err("/kill main must be rejected");
    assert!(kill_main_err.to_string().contains("main"));

    let SlashOutcome::Output(kill_out) =
        execute_slash_command(SlashCommand::Kill("auditor".to_owned()), &ctrl)
            .await
            .expect("/kill auditor")
    else {
        panic!("expected Output");
    };
    assert!(kill_out.contains("swarm:killed:auditor"));

    // Check HudUpdated reflects aborted auditor lane
    let mut saw_aborted = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let ControllerEvent::HudUpdated(hud) = ev
            && hud
                .lanes
                .iter()
                .any(|l| l.role_label.eq_ignore_ascii_case("auditor") && l.status == "aborted")
        {
            saw_aborted = true;
        }
    }
    assert!(saw_aborted, "expected HUD lane 'auditor' marked aborted");

    let SlashOutcome::Output(retest_out) =
        execute_slash_command(SlashCommand::Retest(Some("verifier".to_owned())), &ctrl)
            .await
            .expect("/retest verifier")
    else {
        panic!("expected Output");
    };
    assert!(retest_out.contains("verifier"));

    let SlashOutcome::Output(graph_out) =
        execute_slash_command(SlashCommand::Graph, &ctrl)
            .await
            .expect("/graph")
    else {
        panic!("expected Output");
    };
    assert!(graph_out.contains("[custom-hook]") && graph_out.contains("Swarm Graph"));

    let SlashOutcome::Output(detach_out) =
        execute_slash_command(SlashCommand::Detach, &ctrl)
            .await
            .expect("/detach")
    else {
        panic!("expected Output");
    };
    assert!(detach_out.contains("swarm:detached"));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_driver_handles_team_focus_at_steering_kill_retest_graph_detach_without_hang() {
    let ws = TempDirGuard::new("r6_plain_driver");
    let hook = Arc::new(RecordingBackendHook::default());
    let profile = load_local_test_profile(&[]);
    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn_with_options(
        ControllerConfig {
            profile,
            workdir: ws.path().to_path_buf(),
            session_dir: Some(ws.path().join("sess")),
            resume: None,
            initial_prompt: None,
            mock_script: None,
            run_stop_without_writes: true,
            locale: Locale::ZhCn,
            qioqio_home: Some(ws.path().join("qhome")),
        },
        ControllerSpawnOptions {
            backend_hook: hook.clone(),
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn");

    let driver = PlainInputDriver::from_reader(Box::new(ScriptedReader(VecDeque::from(vec![
        Ok("/team ctf-strike".to_owned()),
        Ok("/focus exploiter".to_owned()),
        Ok("@exploiter check SSRF pivot".to_owned()),
        Ok("@unknownagent test".to_owned()),
        Ok("/kill main".to_owned()),
        Ok("/kill exploiter".to_owned()),
        Ok("/retest exploiter".to_owned()),
        Ok("/graph".to_owned()),
        Ok("/detach".to_owned()),
        Ok("/focus main".to_owned()),
        Ok("/quit".to_owned()),
    ]))));

    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_plain_with_driver(ctrl, ev_rx, hitl_rx, driver, None, false),
    )
    .await
    .expect("plain driver must not hang on @<agent_id> steering")
    .expect("plain driver exited cleanly");

    let recorded = hook.calls.lock().expect("lock").clone();
    assert_eq!(
        recorded,
        vec![
            "team:ctf-strike".to_owned(),
            "steer:exploiter:check SSRF pivot".to_owned(),
            "kill:exploiter".to_owned(),
            "retest:exploiter".to_owned(),
            "graph".to_owned(),
            "detach".to_owned(),
        ]
    );
}

#[test]
fn palette_and_i18n_complete_all_ten_r2_to_r6_slash_commands() {
    let required = [
        "/history",
        "/seed",
        "/plan",
        "/approve",
        "/team",
        "/retest",
        "/graph",
        "/detach",
        "/focus",
        "/kill",
    ];
    let zh_help = format_help_text_for(Locale::ZhCn);
    let en_help = format_help_text_for(Locale::EnUs);
    let items = build_command_palette_items(
        &Default::default(),
        &Default::default(),
        SettingScope::Session,
        Locale::ZhCn,
    );

    for cmd in required {
        assert!(
            SLASH_COMMANDS.iter().any(|s| s.name == cmd),
            "missing {cmd} in SLASH_COMMANDS"
        );
        assert!(en_help.contains(cmd), "en /help missing {cmd}");
        assert!(zh_help.contains(cmd), "zh /help missing {cmd}");

        let item = items
            .iter()
            .find(|it| it.slash_alias.as_deref() == Some(cmd))
            .unwrap_or_else(|| panic!("missing palette item for {cmd}"));
        assert!(!item.desc(Locale::EnUs).is_empty(), "empty en desc for {cmd}");
        assert!(!item.desc(Locale::ZhCn).is_empty(), "empty zh desc for {cmd}");

        let mut palette = PaletteState::with_items(
            crate::interactive::palette::PaletteMode::CommandPalette,
            items.clone(),
        );
        palette.set_query(cmd.to_owned());
        assert!(
            palette
                .filtered_indices
                .iter()
                .any(|&i| palette.items[i].slash_alias.as_deref() == Some(cmd)),
            "PaletteWidget query '{cmd}' did not match {cmd}"
        );
    }

    assert!(items.iter().any(|it| matches!(
        &it.action,
        PaletteAction::SwitchTeam { preset } if preset == "audit-wolfpack"
    )));
    assert!(items.iter().any(|it| matches!(
        &it.action,
        PaletteAction::FocusAgent { target } if target == "main"
    )));

    // Verify new M5 bilingual keys exist in both locales
    for key in [
        TextKey::FocusCurrentFmt,
        TextKey::FocusSwitchedFmt,
        TextKey::FocusUnknownAgentErrFmt,
        TextKey::FocusUsage,
        TextKey::HudFocusedTagPrefix,
        TextKey::KillMainRejectedErr,
        TextKey::KillUsage,
        TextKey::RetestUsage,
        TextKey::SteerEmptyMessageErrFmt,
        TextKey::SteerUnknownTargetErrFmt,
    ] {
        assert!(!tr(Locale::EnUs, key).is_empty(), "en empty for {key:?}");
        assert!(!tr(Locale::ZhCn, key).is_empty(), "zh empty for {key:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn team_preset_blocks_turn05_overwrite_on_first_prompt() {
    let ws = TempDirGuard::new("r6_team_blocks_turn05");
    std::fs::create_dir_all(ws.path().join("src")).expect("mkdir src");
    std::fs::write(ws.path().join("src/lib.rs"), "pub fn x() {}\n").expect("write lib.rs");
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({ "schema_version": 1, "turns": [mock_echo_turn("turn1_after_team")] }),
    );
    let mut profile = load_local_test_profile(&[]);
    profile
        .plugins
        .config
        .m07_deterministic_verifier
        .stop_verify_commands
        .clear();
    let (ctrl, mut ev_rx, _hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: false,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn");

    let SlashOutcome::Output(team_out) =
        execute_slash_command(SlashCommand::Team(Some("audit-wolfpack".to_owned())), &ctrl)
            .await
            .expect("/team audit-wolfpack")
    else {
        panic!("expected Output");
    };
    assert!(team_out.contains("code-audit"), "{team_out}");
    while ev_rx.try_recv().is_ok() {}

    ctrl.submit_input("@src/lib.rs explain this")
        .await
        .expect("submit Turn 1");
    let turn_evs = collect_until_idle(&mut ev_rx, 10).await;
    assert!(
        !turn_evs
            .iter()
            .any(|e| matches!(e, ControllerEvent::Turn05AutoSwitched(Some(_)))),
        "Turn-0.5 must NOT overwrite explicit /team selection: {turn_evs:?}"
    );

    let SlashOutcome::Output(graph_out) = execute_slash_command(SlashCommand::Graph, &ctrl)
        .await
        .expect("/graph")
    else {
        panic!("expected Output");
    };
    assert!(graph_out.contains("scenario=code-audit"), "{graph_out}");
    assert!(graph_out.contains("untrusted=true"), "{graph_out}");
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));
    ctrl.shutdown().await.expect("shutdown");
}
