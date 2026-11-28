use std::collections::BTreeMap;
use std::path::PathBuf;

use qioqio_profiles::{ProfileConfig, UserAuxConfig};
use rusqlite::{Connection, params};

use crate::auth::scanner::ScannerEnv;
use crate::i18n::Locale;
use crate::interactive::backend_hook::{
    ControllerBackendHook, OfflineDefaultBackendHook, TeamPreset,
};
use crate::interactive::controller::{
    ControllerConfig, ControllerSpawnOptions, InteractiveSessionController, is_untrusted_env_value,
    is_untrusted_profile,
};
use crate::interactive::doctor::{
    ToolProbeResult, ToolProbeRunner, ToolProbeSpec, format_doctor_text,
    format_doctor_text_with_probe,
};
use crate::interactive::onboarding::{OnboardingSession, SetupStep};
use crate::interactive::palette::{
    PaletteAction, PaletteMode, PaletteState, build_command_palette_items,
};
use crate::interactive::settings::SettingScope;
use crate::interactive::slash::{
    SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command_localized,
};
use crate::interactive::tests::{TempDirGuard, load_local_test_profile};

struct MockProbeRunner {
    entries: BTreeMap<&'static str, ToolProbeResult>,
}

impl ToolProbeRunner for MockProbeRunner {
    fn probe(&self, spec: &ToolProbeSpec, _env: &ScannerEnv) -> Option<ToolProbeResult> {
        self.entries.get(spec.bin).cloned()
    }
}

#[test]
fn rusqlite_bundled_supports_fts5_and_bm25() {
    let conn = Connection::open_in_memory().expect("open in-memory sqlite");
    conn.execute_batch(
        "CREATE VIRTUAL TABLE hist_fts USING fts5(session_id, title, body, tokenize='unicode61');",
    )
    .expect("create fts5 virtual table");
    conn.execute(
        "INSERT INTO hist_fts (session_id, title, body) VALUES (?1, ?2, ?3)",
        params!["s1", "audit", "rusqlite fts5 bm25 memory search"],
    )
    .expect("insert s1");
    conn.execute(
        "INSERT INTO hist_fts (session_id, title, body) VALUES (?1, ?2, ?3)",
        params!["s2", "notes", "unrelated session content"],
    )
    .expect("insert s2");

    let mut stmt = conn
        .prepare("SELECT session_id, bm25(hist_fts) AS score FROM hist_fts WHERE hist_fts MATCH ?1 ORDER BY score")
        .expect("prepare bm25 query");
    let rows: Vec<(String, f64)> = stmt
        .query_map(params!["fts5"], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query fts5")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect rows");

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "s1");
    assert!(rows[0].1.is_finite() && rows[0].1 < 0.0, "score={}", rows[0].1);
}

#[test]
fn doctor_extended_probes_report_versions_and_heimdall_rs_alias_via_mock_runner() {
    let qhome = TempDirGuard::new("doctor_mock_home");
    let profile = ProfileConfig::default();
    let env = ScannerEnv::with_home(qhome.path());
    let mut entries = BTreeMap::new();
    for (bin, found_bin, ver) in [
        ("heimdall", "heimdall-rs", "heimdall-rs 0.9.0"),
        ("bifrost", "bifrost", "bifrost 0.4.2"),
        ("forge", "forge", "forge 0.3.0"),
        ("cast", "cast", "cast 0.3.0"),
        ("anvil", "anvil", "anvil 0.3.0"),
        ("slither", "slither", "0.10.3"),
        ("aderyn", "aderyn", "aderyn 0.1.9"),
        ("tmux", "tmux", "tmux 3.4"),
    ] {
        entries.insert(
            bin,
            ToolProbeResult {
                found_bin: found_bin.to_owned(),
                path: PathBuf::from(format!("/opt/tools/{found_bin}")),
                version: Some(ver.to_owned()),
            },
        );
    }
    let runner = MockProbeRunner { entries };

    let en = format_doctor_text_with_probe(Locale::EnUs, &profile, qhome.path(), &env, &runner);
    let zh = format_doctor_text_with_probe(Locale::ZhCn, &profile, qhome.path(), &env, &runner);
    for text in [&en, &zh] {
        for kw in [
            "heimdall (heimdall-rs)",
            "heimdall-rs 0.9.0",
            "bifrost 0.4.2",
            "forge 0.3.0",
            "cast 0.3.0",
            "anvil 0.3.0",
            "slither",
            "0.10.3",
            "aderyn 0.1.9",
            "tmux 3.4",
        ] {
            assert!(text.contains(kw), "missing '{kw}' in:\n{text}");
        }
    }
    assert!(en.contains("ready"));
    assert!(zh.contains("已就绪"));
}

#[test]
fn doctor_missing_audit_tools_and_tmux_are_non_blocking_with_bilingual_mux_fallback() {
    let qhome = TempDirGuard::new("doctor_empty_home");
    let profile = ProfileConfig::default();
    let env = ScannerEnv::with_home(qhome.path());
    let runner = MockProbeRunner {
        entries: BTreeMap::new(),
    };

    let en = format_doctor_text_with_probe(Locale::EnUs, &profile, qhome.path(), &env, &runner);
    let zh = format_doctor_text_with_probe(Locale::ZhCn, &profile, qhome.path(), &env, &runner);

    assert!(en.contains("Smart Contract Audit Toolchain (optional):"));
    assert!(en.contains("missing (optional, non-blocking)"));
    assert!(en.contains("auto-fallback to built-in cross-platform mux engine"));

    assert!(zh.contains("智能合约审计工具链（可选）:"));
    assert!(zh.contains("未安装（可选，不阻塞常规使用）"));
    assert!(zh.contains("自动回退内置跨平台 mux 引擎"));

    for tool in ["heimdall", "bifrost", "forge", "cast", "anvil", "slither", "aderyn", "tmux"] {
        assert!(en.contains(tool), "en missing {tool}");
        assert!(zh.contains(tool), "zh missing {tool}");
    }
}

#[cfg(unix)]
#[test]
fn default_tool_probe_runner_discovers_fake_heimdall_rs_and_tmux_on_temp_path() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDirGuard::new("doctor_fake_bins");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("create fake bin dir");

    let heimdall_path = bin_dir.join("heimdall-rs");
    std::fs::write(&heimdall_path, "#!/bin/sh\necho 'heimdall-rs 0.9.1-test'\n").expect("write heimdall-rs");
    std::fs::set_permissions(&heimdall_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod heimdall-rs");

    let tmux_path = bin_dir.join("tmux");
    std::fs::write(&tmux_path, "#!/bin/sh\necho 'tmux 3.4-test'\n").expect("write tmux");
    std::fs::set_permissions(&tmux_path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod tmux");

    let mut env = ScannerEnv::with_home(tmp.path());
    env.path = Some(bin_dir.into_os_string());
    let profile = ProfileConfig::default();

    let out = format_doctor_text(Locale::EnUs, &profile, tmp.path(), &env);
    assert!(out.contains("heimdall-rs 0.9.1-test"), "out:\n{out}");
    assert!(out.contains("tmux 3.4-test"), "out:\n{out}");
    assert!(out.contains("forge: missing (optional, non-blocking)"), "out:\n{out}");
}

#[test]
fn onboarding_step5_summary_includes_extended_doctor_probes() {
    let qhome = TempDirGuard::new("onboarding_r5_step5");
    let env = ScannerEnv::with_home(qhome.path());
    let mut session = OnboardingSession::new(Locale::EnUs, qhome.path().to_path_buf(), &env);

    assert_eq!(session.step, SetupStep::Step1Language);
    assert!(session.submit_line("zh").unwrap().is_none());
    assert!(session.submit_line("skip").unwrap().is_none());
    assert!(session.submit_line("").unwrap().is_none());
    assert_eq!(session.step, SetupStep::Step4Scenario);

    let mut entries = BTreeMap::new();
    entries.insert(
        "forge",
        ToolProbeResult {
            found_bin: "forge".to_owned(),
            path: PathBuf::from("/tmp/forge"),
            version: Some("forge 0.2.0".to_owned()),
        },
    );
    let runner = MockProbeRunner { entries };
    let res = session
        .finish_and_persist_with_env_and_probe(&env, &runner)
        .expect("finish_and_persist_with_env_and_probe");
    let joined = res.summary_lines.join("\n");
    assert!(joined.contains("forge 0.2.0"), "joined:\n{joined}");
    assert!(joined.contains("智能合约审计工具链（可选）"), "joined:\n{joined}");
    assert!(joined.contains("内置跨平台 mux 引擎"), "joined:\n{joined}");
}

#[test]
fn slash_slots_parse_and_palette_history_search_smoke() {
    for (line, expected) in [
        ("/history", SlashCommand::History(None)),
        ("/history sqlite fts5", SlashCommand::History(Some("sqlite fts5".to_owned()))),
        ("/plan", SlashCommand::Plan(None)),
        ("/plan on", SlashCommand::Plan(Some("on".to_owned()))),
        ("/approve", SlashCommand::Approve),
        ("/focus", SlashCommand::Focus(None)),
        ("/focus worker", SlashCommand::Focus(Some("worker".to_owned()))),
        ("/kill worker-1", SlashCommand::Kill("worker-1".to_owned())),
        ("/team", SlashCommand::Team(None)),
        ("/team audit-wolfpack", SlashCommand::Team(Some("audit-wolfpack".to_owned()))),
        ("/retest", SlashCommand::Retest(None)),
        ("/retest case_42", SlashCommand::Retest(Some("case_42".to_owned()))),
        ("/graph", SlashCommand::Graph),
        ("/detach", SlashCommand::Detach),
    ] {
        assert_eq!(
            parse_slash_command_localized(line, Locale::EnUs).expect("en parse"),
            Some(expected.clone())
        );
        assert_eq!(
            parse_slash_command_localized(line, Locale::ZhCn).expect("zh parse"),
            Some(expected)
        );
    }

    let multiline_seed = "/seed curl 'https://api.example.com/login' \\\n  -H 'Cookie: session=abc'";
    let parsed_seed = parse_slash_command_localized(multiline_seed, Locale::ZhCn)
        .expect("parse multiline seed")
        .expect("some seed");
    match parsed_seed {
        SlashCommand::Seed(payload) => {
            assert!(payload.contains("Cookie: session=abc"));
            assert!(payload.contains('\n'));
        }
        other => panic!("unexpected parsed command: {other:?}"),
    }
    assert!(parse_slash_command_localized("/seed", Locale::ZhCn).is_err());

    let hist_state = PaletteState::for_mode(PaletteMode::HistorySearch);
    assert_eq!(hist_state.mode(), PaletteMode::HistorySearch);

    let items = build_command_palette_items(
        &ProfileConfig::default(),
        &UserAuxConfig::default(),
        SettingScope::Session,
        Locale::ZhCn,
    );
    let hist_item = items
        .iter()
        .find(|it| it.slash_alias.as_deref() == Some("/history"))
        .expect("/history palette item");
    assert_eq!(
        hist_item.action,
        PaletteAction::OpenMode(PaletteMode::HistorySearch)
    );
}

#[test]
fn untrusted_detection_covers_env_and_profiles() {
    assert!(is_untrusted_env_value(Some("1")));
    assert!(is_untrusted_env_value(Some("TRUE")));
    assert!(is_untrusted_env_value(Some(" yes ")));
    assert!(!is_untrusted_env_value(Some("0")));
    assert!(!is_untrusted_env_value(None));

    let mut p = ProfileConfig::default();
    assert!(!is_untrusted_profile(&p));
    p.scenario.id = "code-audit".to_owned();
    assert!(is_untrusted_profile(&p));
    p.scenario.id = "pentest-ctf".to_owned();
    assert!(is_untrusted_profile(&p));
    p.scenario.id = "software-dev".to_owned();
    p.sandbox.read_only_rootfs = true;
    assert!(is_untrusted_profile(&p));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_backend_hook_slots_and_untrusted_spawn_options_work_offline() {
    let ws = TempDirGuard::new("m1_ctrl_slots");
    let profile = load_local_test_profile(&[]);
    let (ctrl, _event_rx, _) = InteractiveSessionController::spawn_with_options(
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
            untrusted_repo: true,
            ..ControllerSpawnOptions::default()
        },
    )
    .await
    .expect("spawn_with_options");

    assert!(ctrl.is_untrusted_repo());

    std::fs::write(
        ws.path().join("login.har"),
        serde_json::json!({
            "log": {
                "version": "1.2",
                "entries": [{
                    "request": {
                        "method": "POST",
                        "url": "https://api.example.com/login",
                        "headers": [
                            {"name": "Cookie", "value": "sid=demo_seed_token_1234"}
                        ]
                    }
                }]
            }
        })
        .to_string(),
    )
    .expect("write login.har");

    for (cmd, needle) in [
        (SlashCommand::History(Some("fts".to_owned())), "FTS5"),
        (SlashCommand::Seed("login.har".to_owned()), "core:auth_seeds"),
        (SlashCommand::Plan(Some("on".to_owned())), "Plan Mode"),
        (SlashCommand::Approve, "/approve"),
        (SlashCommand::Team(Some("audit-wolfpack".to_owned())), "audit-wolfpack"),
        (SlashCommand::Focus(Some("auditor".to_owned())), "auditor"),
        (SlashCommand::Kill("worker-2".to_owned()), "swarm:killed:worker-2"),
        (SlashCommand::Retest(Some("t1".to_owned())), "t1"),
        (SlashCommand::Graph, "Swarm Graph"),
        (SlashCommand::Detach, "swarm:detached"),
    ] {
        let SlashOutcome::Output(out) = execute_slash_command(cmd, &ctrl)
            .await
            .expect("execute slash slot")
        else {
            panic!("expected SlashOutcome::Output");
        };
        assert!(out.contains(needle), "missing '{needle}' in '{out}'");
    }

    assert!(execute_slash_command(SlashCommand::Team(Some("invalid-team".to_owned())), &ctrl).await.is_err());

    let ctx = crate::interactive::backend_hook::BackendHookContext {
        workdir: ws.path().to_path_buf(),
        session_dir: ws.path().join("sess"),
        session_id: ctrl.session_id().clone(),
        scenario_id: "code-audit".to_owned(),
        active_role: "auditor".to_owned(),
        locale: Locale::ZhCn,
        untrusted_repo: true,
        active_agents: vec!["auditor".to_owned(), "verifier".to_owned()],
        blackboard: ctrl.blackboard().clone(),
        session: ctrl.session().clone(),
    };
    let steer_res = OfflineDefaultBackendHook
        .steer_agent("auditor", "check reentrancy", &ctx)
        .await
        .expect("steer_agent");
    assert!(steer_res.accepted);
    assert_eq!(steer_res.target_id.as_deref(), Some("auditor"));
    assert_eq!(TeamPreset::parse("ctf-strike"), Some(TeamPreset::CtfStrike));

    ctrl.shutdown().await.expect("shutdown");
}
