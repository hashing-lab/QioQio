use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use qioqio_profiles::ProfileConfig;

use qioqio_cli::auth::scanner::ScannerEnv;
use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::controller::InteractiveSessionController;
use qioqio_cli::interactive::doctor::{
    EXTENDED_TOOL_PROBES, ToolProbeResult, format_doctor_text, format_doctor_text_with_probe,
};
use qioqio_cli::interactive::onboarding::{OnboardingSession, SetupStep};
use qioqio_cli::interactive::slash::{
    SLASH_COMMANDS, SlashCommand, SlashOutcome, execute_slash_command,
    parse_slash_command_localized,
};

use crate::common::{MockScriptBuilder, TestDir};
use crate::helpers::{
    MockProbeRunner, chat_plain_cmd, controller_cfg, load_local_dev_profile,
    new_isolated_tui_state, render_tui, run_async, write_fake_contract_bins,
};

#[test]
fn t1_e4_doctor_detects_contract_chain_and_tmux() {
    let dir = TestDir::new("e4_detect_all");
    let fake_bin = write_fake_contract_bins(&dir, true);
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("en-US")
        .env("PATH", &fake_bin)
        .run_with_stdin(b"/doctor\n/quit\n");

    assert!(out.success, "/doctor failed: {}", out.stderr);
    for kw in [
        "heimdall (heimdall-rs)",
        "heimdall-rs 0.9.1",
        "bifrost 0.4.2",
        "forge 0.3.0",
        "cast 0.3.0",
        "anvil 0.3.0",
        "0.10.3",
        "aderyn 0.1.9",
        "tmux 3.4",
    ] {
        assert!(out.stdout.contains(kw), "missing '{kw}' in:\n{}", out.stdout);
    }
}

#[test]
fn t1_e4_doctor_en_and_zh_bilingual_labels() {
    let dir = TestDir::new("e4_bilingual");
    let fake_bin = write_fake_contract_bins(&dir, true);
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let en = chat_plain_cmd(&dir, &dir.child("sess_en"), "software-dev", &mock)
        .with_lang("en-US")
        .env("PATH", &fake_bin)
        .run_with_stdin(b"/doctor\n/quit\n");
    assert!(en.success);
    assert!(en.stdout.contains("Smart Contract Audit Toolchain (optional):"));
    assert!(en.stdout.contains("ready"));

    let zh = chat_plain_cmd(&dir, &dir.child("sess_zh"), "software-dev", &mock)
        .with_lang("zh-CN")
        .env("PATH", &fake_bin)
        .run_with_stdin(b"/doctor\n/quit\n");
    assert!(zh.success);
    assert!(zh.stdout.contains("智能合约审计工具链（可选）:"));
    assert!(zh.stdout.contains("已就绪"));
}

#[test]
fn t1_e4_setup_step5_includes_extended_probes() {
    let dir = TestDir::new("e4_setup_step5");
    let mut env = ScannerEnv::with_home(dir.home_dir());
    env.path = Some(OsString::new());
    let mut session = OnboardingSession::new(Locale::EnUs, dir.qioqio_home(), &env);
    assert_eq!(session.step, SetupStep::Step1Language);
    assert!(session.submit_line("en").expect("step1").is_none());
    assert!(session.submit_line("skip").expect("step2").is_none());
    assert!(session.submit_line("").expect("step3").is_none());
    assert_eq!(session.step, SetupStep::Step4Scenario);

    let mut entries = BTreeMap::new();
    entries.insert(
        "forge",
        ToolProbeResult {
            found_bin: "forge".to_owned(),
            path: PathBuf::from("/fake/bin/forge"),
            version: Some("forge 0.3.0".to_owned()),
        },
    );
    let runner = MockProbeRunner { entries };
    let res = session
        .finish_and_persist_with_env_and_probe(&env, &runner)
        .expect("step5 finish");
    let joined = res.summary_lines.join("\n");
    assert!(joined.contains("forge 0.3.0"), "joined:\n{joined}");
    assert!(joined.contains("Smart Contract Audit Toolchain (optional):"));
    assert!(joined.contains("auto-fallback to built-in cross-platform mux engine"));
}

#[test]
fn t1_e4_plain_doctor_command_nonblocking() {
    let dir = TestDir::new("e4_plain_nonblock");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("en-US")
        .env("PATH", "")
        .run_with_stdin(b"/doctor\n/quit\n");

    assert!(out.success, "empty PATH /doctor must exit 0: {}", out.stderr);
    assert!(out.stdout.contains("missing (optional, non-blocking)"));
    assert!(out.stdout.contains("mux engine"));
}

#[test]
fn t1_e4_tui_doctor_renders_in_test_backend() {
    run_async(async {
        let dir = TestDir::new("e4_tui_render");
        let profile = load_local_dev_profile("software-dev");
        let (ctrl, _, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("sess"),
            profile,
            None,
            Locale::EnUs,
        ))
        .await
        .expect("spawn controller");

        let SlashOutcome::Output(doc_text) = execute_slash_command(SlashCommand::Doctor, &ctrl)
            .await
            .expect("/doctor")
        else {
            panic!("expected Output");
        };

        let mut state = new_isolated_tui_state(&dir, Locale::EnUs);
        state.push_system_notice(doc_text);
        let wide = render_tui(&mut state, 120, 32);
        assert!(wide.contains("Smart Contract Audit Toolchain"), "wide:\n{wide}");
        assert!(wide.contains("tmux"), "wide:\n{wide}");

        let narrow = render_tui(&mut state, 80, 24);
        assert!(narrow.contains("tmux"), "narrow:\n{narrow}");
        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t2_e4_all_tools_missing_non_blocking() {
    let dir = TestDir::new("e4_all_missing");
    let mut env = ScannerEnv::with_home(dir.home_dir());
    env.path = Some(OsString::new());
    let profile = ProfileConfig::default();

    let text = format_doctor_text(Locale::EnUs, &profile, &dir.qioqio_home(), &env);
    for spec in EXTENDED_TOOL_PROBES {
        assert!(text.contains(spec.display_name), "missing {}", spec.display_name);
    }
    assert!(text.contains("missing (optional, non-blocking)"));
    assert!(text.contains("auto-fallback to built-in cross-platform mux engine"));

    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");
    let out = chat_plain_cmd(&dir, &dir.child("sess"), "software-dev", &mock)
        .env("PATH", "")
        .run_with_stdin(b"/doctor\n/quit\n");
    assert!(out.success);
}

#[test]
fn t2_e4_heimdall_rs_alias_detected() {
    let dir = TestDir::new("e4_heimdall_alias");
    dir.write_fake_bin("heimdall-rs", "#!/bin/sh\necho 'heimdall-rs 0.9.1'\n");
    let fake_bin = dir.child(".fake_bin");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &dir.child("sess"), "software-dev", &mock)
        .with_lang("en-US")
        .env("PATH", &fake_bin)
        .run_with_stdin(b"/doctor\n/quit\n");
    assert!(out.success);
    assert!(
        out.stdout.contains("heimdall (heimdall-rs): ready (heimdall-rs 0.9.1)"),
        "expected heimdall-rs alias detection:\n{}",
        out.stdout
    );
}

#[test]
fn t2_e4_missing_tmux_triggers_mux_fallback_hint() {
    let dir = TestDir::new("e4_missing_tmux");
    let fake_bin = write_fake_contract_bins(&dir, false);
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let en = chat_plain_cmd(&dir, &dir.child("sess_en"), "software-dev", &mock)
        .with_lang("en-US")
        .env("PATH", &fake_bin)
        .run_with_stdin(b"/doctor\n/quit\n");
    assert!(en.success);
    assert!(en.stdout.contains("forge: ready"));
    assert!(en.stdout.contains("auto-fallback to built-in cross-platform mux engine"));

    let zh = chat_plain_cmd(&dir, &dir.child("sess_zh"), "software-dev", &mock)
        .with_lang("zh-CN")
        .env("PATH", &fake_bin)
        .run_with_stdin(b"/doctor\n/quit\n");
    assert!(zh.success);
    assert!(zh.stdout.contains("forge: 已就绪"));
    assert!(zh.stdout.contains("自动回退内置跨平台 mux 引擎"));
}

#[test]
fn t2_e4_failing_version_command_does_not_crash() {
    let dir = TestDir::new("e4_bad_ver");
    dir.write_fake_bin("forge", "#!/bin/sh\nexit 1\n");
    dir.write_fake_bin("slither", "#!/bin/sh\necho '' >&2\nexit 2\n");
    let fake_bin = dir.child(".fake_bin");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &dir.child("sess"), "software-dev", &mock)
        .with_lang("en-US")
        .env("PATH", &fake_bin)
        .run_with_stdin(b"/doctor\n/quit\n");

    assert!(out.success, "failing --version binary must not crash /doctor");
    assert!(out.stdout.contains("forge: ready"));
    assert!(out.stdout.contains("slither: ready"));
}

#[test]
fn t2_e4_partial_toolchain_mixed_ready_missing() {
    let dir = TestDir::new("e4_partial");
    dir.write_fake_bin("forge", "#!/bin/sh\necho 'forge 0.3.0'\n");
    dir.write_fake_bin("cast", "#!/bin/sh\necho 'cast 0.3.0'\n");
    dir.write_fake_bin("tmux", "#!/bin/sh\necho 'tmux 3.4'\n");
    let fake_bin = dir.child(".fake_bin");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &dir.child("sess"), "software-dev", &mock)
        .with_lang("en-US")
        .env("PATH", &fake_bin)
        .run_with_stdin(b"/doctor\n/quit\n");

    assert!(out.success);
    assert!(out.stdout.contains("forge: ready (forge 0.3.0)"));
    assert!(out.stdout.contains("cast: ready (cast 0.3.0)"));
    assert!(out.stdout.contains("tmux: ready (tmux 3.4)"));
    for absent in ["heimdall (heimdall-rs)", "bifrost", "anvil", "slither", "aderyn"] {
        let needle = format!("{absent}: missing (optional, non-blocking)");
        assert!(out.stdout.contains(&needle), "missing '{needle}' in:\n{}", out.stdout);
    }
}

#[test]
fn t3_p5_mid_session_lang_switch_doctor_and_team_slashed() {
    let dir = TestDir::new("p5_lang_doc_team");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("en-US")
        .env("PATH", "")
        .run_with_stdin(b"/lang zh\n/doctor\n/team dev-squad\n/quit\n");

    assert!(out.success, "p5 failed: {}", out.stderr);
    let expected_lang = format!("{} zh-CN", tr(Locale::ZhCn, TextKey::LangSwitchedPrefix));
    assert!(out.stdout.contains(&expected_lang), "out:\n{}", out.stdout);
    assert!(out.stdout.contains("智能合约审计工具链（可选）:"), "out:\n{}", out.stdout);
    assert!(out.stdout.contains("自动回退内置跨平台 mux 引擎"), "out:\n{}", out.stdout);
    assert!(out.stdout.contains("dev-squad"), "out:\n{}", out.stdout);

    // Confirm slash names stay English in zh-CN
    for (name, sample) in [
        ("/doctor", "/doctor"),
        ("/team", "/team dev-squad"),
        ("/history", "/history"),
        ("/seed", "/seed login.har"),
        ("/plan", "/plan"),
        ("/approve", "/approve"),
    ] {
        assert!(SLASH_COMMANDS.iter().any(|s| s.name == name));
        assert!(
            parse_slash_command_localized(sample, Locale::ZhCn)
                .expect("valid English slash command in zh-CN")
                .is_some()
        );
    }
}

#[test]
fn t4_s5_bilingual_contract_doctor_onboarding() {
    let dir = TestDir::new("s5_onboarding");
    let fake_bin = write_fake_contract_bins(&dir, false);
    let mut env = ScannerEnv::with_home(dir.home_dir());
    env.path = Some(fake_bin.clone().into_os_string());

    // 1) Isolated onboarding Step 1..5 in zh-CN with extended probes
    let mut session = OnboardingSession::new(Locale::EnUs, dir.qioqio_home(), &env);
    assert!(session.submit_line("zh").expect("s1").is_none());
    assert!(session.submit_line("skip").expect("s2").is_none());
    assert!(session.submit_line("").expect("s3").is_none());
    let runner = crate::helpers::MockProbeRunner {
        entries: EXTENDED_TOOL_PROBES
            .iter()
            .filter(|s| s.bin != "tmux")
            .map(|s| {
                (
                    s.bin,
                    ToolProbeResult {
                        found_bin: s.aliases.first().copied().unwrap_or(s.bin).to_owned(),
                        path: fake_bin.join(s.aliases.first().copied().unwrap_or(s.bin)),
                        version: Some(format!("{} test-1.0", s.bin)),
                    },
                )
            })
            .collect(),
    };
    let setup_res = session
        .finish_and_persist_with_env_and_probe(&env, &runner)
        .expect("finish onboarding");
    let summary = setup_res.summary_lines.join("\n");
    assert!(summary.contains("heimdall test-1.0"));
    assert!(summary.contains("自动回退内置跨平台 mux 引擎"));
    assert!(dir.qioqio_home().join("config.toml").is_file());

    // 2) /doctor subprocess verification in both en-US and zh-CN with isolated PATH & HOME
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");
    for (lang, expected_mux) in [
        ("en-US", "auto-fallback to built-in cross-platform mux engine"),
        ("zh-CN", "自动回退内置跨平台 mux 引擎"),
    ] {
        let out = chat_plain_cmd(&dir, &dir.child(&format!("sess_{lang}")), "software-dev", &mock)
            .with_lang(lang)
            .env("PATH", &fake_bin)
            .run_with_stdin(b"/doctor\n/quit\n");
        assert!(out.success, "{lang} /doctor failed: {}", out.stderr);
        for bin in ["heimdall-rs 0.9.1", "bifrost 0.4.2", "forge 0.3.0", "cast 0.3.0", "anvil 0.3.0", "0.10.3", "aderyn 0.1.9"] {
            assert!(out.stdout.contains(bin), "{lang} missing {bin}");
        }
        assert!(out.stdout.contains(expected_mux), "{lang} missing mux fallback");
    }

    // Also confirm format_doctor_text_with_probe works cleanly with MockProbeRunner
    let direct = format_doctor_text_with_probe(
        Locale::EnUs,
        &ProfileConfig::default(),
        &dir.qioqio_home(),
        &env,
        &runner,
    );
    assert!(direct.contains("aderyn test-1.0"));
}
