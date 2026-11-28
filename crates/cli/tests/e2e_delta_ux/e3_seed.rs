use std::collections::BTreeMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::{BlackboardLayer, EventPayload, FinishReason, TokenUsage};
use serde_json::json;

use qioqio_cli::i18n::{Locale, TextKey, tr};
use qioqio_cli::interactive::controller::InteractiveSessionController;
use qioqio_cli::interactive::plain::{PlainInputDriver, run_plain_with_driver};
use qioqio_cli::interactive::seed::{
    AUTH_SEEDS_BLACKBOARD_KEY, AuthSeedBundle, SeedSourceKind, mask_seed_secret, parse_seed_input,
};
use qioqio_cli::interactive::slash::{
    SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command_localized,
};
use qioqio_cli::interactive::tui::{TuiAction, handle_key_event};

use crate::common::{MockScriptBuilder, TestDir, read_events_jsonl};
use crate::helpers::{
    ScriptedPlainReader, chat_plain_cmd, collect_until_idle, controller_cfg,
    load_local_dev_profile, new_isolated_tui_state, render_tui, run_async, seed_session_events,
};

const HAR_LONG_COOKIE: &str = "ab12secret998877";
const HAR_LONG_BEARER: &str = "tok_live_9876543210";
const HAR_LONG_CSRF: &str = "csrf_secret_abcdef";

fn write_sample_har(dir: &TestDir, rel: &str) {
    let har = json!({
        "log": {
            "version": "1.2",
            "entries": [{
                "request": {
                    "method": "POST",
                    "url": "https://api.example.test/v1/orders?currency=usd",
                    "headers": [
                        { "name": "Cookie", "value": format!("session_id={HAR_LONG_COOKIE}") },
                        { "name": "Authorization", "value": format!("Bearer {HAR_LONG_BEARER}") },
                        { "name": "X-CSRF-Token", "value": HAR_LONG_CSRF }
                    ]
                }
            }]
        }
    });
    dir.write_file(rel, &har.to_string());
}

#[test]
fn t1_e3_seed_har_file_populates_core_auth_seeds() {
    run_async(async {
        let dir = TestDir::new("e3_har_bb");
        write_sample_har(&dir, "login.har");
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

        let SlashOutcome::Output(out) =
            execute_slash_command(SlashCommand::Seed("login.har".to_owned()), &ctrl)
                .await
                .expect("/seed login.har")
        else {
            panic!("expected Output");
        };
        assert!(out.contains("core:auth_seeds"), "out={out}");

        let entry = ctrl
            .blackboard()
            .read(AUTH_SEEDS_BLACKBOARD_KEY)
            .await
            .expect("bb read")
            .expect("core:auth_seeds populated");
        assert_eq!(entry.layer, BlackboardLayer::Core);
        let bundle: AuthSeedBundle = serde_json::from_value(entry.value).expect("deserialize");
        assert_eq!(bundle.source_kind, SeedSourceKind::HarFile);
        assert_eq!(bundle.origin, "https://api.example.test");
        assert_eq!(
            bundle.cookies.get("session_id").map(String::as_str),
            Some("ab12...[REDACTED]")
        );
        assert_eq!(
            bundle.auth_headers.get("Authorization").map(String::as_str),
            Some("Bearer tok_...[REDACTED]")
        );
        assert_eq!(
            bundle.auth_headers.get("X-CSRF-Token").map(String::as_str),
            Some("csrf...[REDACTED]")
        );
        assert_eq!(bundle.routes.len(), 1);
        assert_eq!(bundle.routes[0].method, "POST");
        assert_eq!(bundle.routes[0].path, "/v1/orders");

        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t1_e3_seed_singleline_curl_extracts_headers() {
    run_async(async {
        let dir = TestDir::new("e3_single_curl");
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

        let cmd = "curl 'https://app.example.test/api/me' -H 'Authorization: Bearer tok_curl_12345678' -H 'Cookie: sid=sess_99887766'";
        let SlashOutcome::Output(out) =
            execute_slash_command(SlashCommand::Seed(cmd.to_owned()), &ctrl)
                .await
                .expect("/seed curl")
        else {
            panic!("expected Output");
        };
        assert!(out.contains("core:auth_seeds"));
        assert!(!out.contains("tok_curl_12345678"));
        assert!(!out.contains("sess_99887766"));

        let entry = ctrl
            .blackboard()
            .read(AUTH_SEEDS_BLACKBOARD_KEY)
            .await
            .expect("bb read")
            .expect("core:auth_seeds");
        let bundle: AuthSeedBundle = serde_json::from_value(entry.value).expect("bundle");
        assert_eq!(bundle.source_kind, SeedSourceKind::CurlCommand);
        assert_eq!(bundle.origin, "https://app.example.test");
        assert_eq!(bundle.routes[0].path, "/api/me");
        assert!(bundle.auth_headers.contains_key("Authorization"));
        assert!(bundle.cookies.contains_key("sid"));

        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t1_e3_seed_multiline_curl_backslash_continuation() {
    run_async(async {
        let dir = TestDir::new("e3_multiline_curl");
        let profile = load_local_dev_profile("software-dev");
        let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("sess"),
            profile,
            None,
            Locale::EnUs,
        ))
        .await
        .expect("spawn controller");

        let ck = "multi_cookie_secret_1122";
        let bearer = "multi_bearer_secret_3344";
        let csrf = "multi_csrf_secret_5566";
        let (reader, prompts, history) = ScriptedPlainReader::new(vec![
            Ok("/seed curl 'https://multi.example.test/v2/profile' \\".to_owned()),
            Ok(format!("  -H 'Authorization: Bearer {bearer}' \\")),
            Ok(format!("  -H 'X-CSRF-Token: {csrf}' \\")),
            Ok(format!("  -H 'Cookie: sid={ck}'")),
            Ok("/quit".to_owned()),
        ]);
        let driver = PlainInputDriver::from_reader(Box::new(reader));
        run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, false)
            .await
            .expect("run_plain_with_driver");

        assert!(prompts.lock().expect("lock").iter().any(|p| p == "... "));
        assert!(history.lock().expect("lock").is_empty());

        let entry = ctrl
            .blackboard()
            .read(AUTH_SEEDS_BLACKBOARD_KEY)
            .await
            .expect("bb read")
            .expect("core:auth_seeds");
        let bundle: AuthSeedBundle = serde_json::from_value(entry.value).expect("bundle");
        assert_eq!(bundle.origin, "https://multi.example.test");
        assert!(bundle.auth_headers.contains_key("Authorization"));
        assert!(bundle.auth_headers.contains_key("X-CSRF-Token"));
        assert!(bundle.cookies.contains_key("sid"));

        let raw_log = std::fs::read_to_string(ctrl.log_path()).expect("read events.jsonl");
        for sec in [ck, bearer, csrf] {
            assert!(!raw_log.contains(sec), "raw secret leaked to log: {sec}");
        }
    });
}

#[test]
fn t1_e3_seed_masks_summary_in_tui_and_plain() {
    // Plain CLI subprocess
    let dir = TestDir::new("e3_masks_ui");
    write_sample_har(&dir, "login.har");
    let sess = dir.child("sess_plain");
    let mock = MockScriptBuilder::new().write_to(&dir, "mock.json");
    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("en-US")
        .run_with_stdin(b"/seed login.har\n/quit\n");
    assert!(out.success, "plain /seed failed: {}", out.stderr);
    assert!(out.stdout.contains("core:auth_seeds"));
    assert!(out.stdout.contains("[REDACTED]"));
    for secret in [HAR_LONG_COOKIE, HAR_LONG_BEARER, HAR_LONG_CSRF] {
        assert!(!out.stdout.contains(secret), "plain stdout leaked {secret}");
    }

    // TUI paste pill -> /seed -> render check
    run_async(async {
        let profile = load_local_dev_profile("software-dev");
        let (ctrl, _, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("sess_tui"),
            profile,
            None,
            Locale::EnUs,
        ))
        .await
        .expect("spawn");

        let mut state = new_isolated_tui_state(&dir, Locale::EnUs);
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for ch in ['s', 'e', 'e', 'd'] {
            handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        let tui_tok = "tui_secret_tok_554433";
        let pasted = format!(
            "curl -X POST 'https://tui.example.test/auth' \\\n  -H 'Authorization: Bearer {tui_tok}' \\\n  -b 'sid=ck_99887766' \\\n  -H 'X-CSRF-Token: x_99887766' \\\n  --data-raw '{{}}'"
        );
        state.handle_bracketed_paste(&pasted);
        let TuiAction::SubmitInput(submitted) =
            handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected SubmitInput");
        };
        let cmd = parse_slash_command_localized(&submitted, Locale::EnUs)
            .expect("parse")
            .expect("slash");
        let SlashOutcome::Output(summary) =
            execute_slash_command(cmd, &ctrl).await.expect("exec /seed")
        else {
            panic!("expected Output");
        };
        state.push_system_notice(summary);
        let screen = render_tui(&mut state, 120, 32);
        assert!(screen.contains("core:auth_seeds"));
        assert!(screen.contains("[REDACTED]"));
        assert!(!screen.contains(tui_tok));
        assert!(!screen.contains("ck_99887766"));
        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t1_e3_seed_registers_redactor_for_subsequent_turns() {
    let dir = TestDir::new("e3_redactor_turn");
    write_sample_har(&dir, "login.har");
    let sess = dir.child("sess");
    let mock = MockScriptBuilder::new()
        .push_text(
            "worker",
            &format!("Echoed cookie={HAR_LONG_COOKIE} bearer={HAR_LONG_BEARER}"),
        )
        .write_to(&dir, "mock.json");

    let out = chat_plain_cmd(&dir, &sess, "software-dev", &mock)
        .with_lang("en-US")
        .run_with_stdin(b"/seed login.har\necho auth state\n/quit\n");
    assert!(out.success, "expected exit 0: {}", out.stderr);
    assert!(!out.stdout.contains(HAR_LONG_COOKIE), "stdout leaked cookie");
    assert!(!out.stdout.contains(HAR_LONG_BEARER), "stdout leaked bearer");
    assert!(
        out.stdout.contains("[REDACTED]"),
        "expected [REDACTED] in downstream output:\n{}",
        out.stdout
    );

    let raw_log = std::fs::read_to_string(sess.join("events.jsonl")).expect("read events.jsonl");
    assert!(!raw_log.contains(HAR_LONG_COOKIE));
    assert!(!raw_log.contains(HAR_LONG_BEARER));
}

#[test]
fn t2_e3_missing_har_path_returns_error() {
    run_async(async {
        let dir = TestDir::new("e3_missing_har");
        for locale in [Locale::EnUs, Locale::ZhCn] {
            let profile = load_local_dev_profile("software-dev");
            let (ctrl, _, _) = InteractiveSessionController::spawn(controller_cfg(
                &dir,
                dir.child("sess"),
                profile,
                None,
                locale,
            ))
            .await
            .expect("spawn");

            let err = execute_slash_command(
                SlashCommand::Seed("/nonexistent/login.har".to_owned()),
                &ctrl,
            )
            .await
            .expect_err("missing har must error");
            let msg = err.to_string();
            assert!(msg.contains("login.har"), "unexpected error: {msg}");
            assert!(
                ctrl.blackboard()
                    .read(AUTH_SEEDS_BLACKBOARD_KEY)
                    .await
                    .expect("read")
                    .is_none()
            );
            ctrl.shutdown().await.expect("shutdown");
        }
    });
}

#[test]
fn t2_e3_malformed_har_json_rejected() {
    run_async(async {
        let dir = TestDir::new("e3_bad_har");
        dir.write_file("bad.har", "{not-valid-json");
        dir.write_file("missing_entries.har", r#"{"log":{"version":"1.2"}}"#);

        let profile = load_local_dev_profile("software-dev");
        let (ctrl, _, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("sess"),
            profile,
            None,
            Locale::EnUs,
        ))
        .await
        .expect("spawn");

        assert!(
            execute_slash_command(SlashCommand::Seed("bad.har".to_owned()), &ctrl)
                .await
                .is_err()
        );
        assert!(
            execute_slash_command(SlashCommand::Seed("missing_entries.har".to_owned()), &ctrl)
                .await
                .is_err()
        );
        assert!(
            ctrl.blackboard()
                .read(AUTH_SEEDS_BLACKBOARD_KEY)
                .await
                .expect("read")
                .is_none()
        );
        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t2_e3_curl_without_auth_headers_or_bad_url() {
    let dir = TestDir::new("e3_curl_edge");
    let bad = parse_seed_input("curl 'not-a-url'", dir.path(), Locale::EnUs);
    assert!(bad.is_err(), "bad URL must error cleanly");

    let no_auth = parse_seed_input(
        "curl 'https://public.example.test/health'",
        dir.path(),
        Locale::EnUs,
    )
    .expect("public curl without auth headers succeeds cleanly");
    assert_eq!(no_auth.bundle.origin, "https://public.example.test");
    assert!(no_auth.bundle.auth_headers.is_empty());
    assert!(no_auth.bundle.cookies.is_empty());
    assert_eq!(no_auth.bundle.routes[0].path, "/health");
}

#[test]
fn t2_e3_short_lt8_vs_long_ge8_secret_masking() {
    run_async(async {
        let dir = TestDir::new("e3_short_vs_long");
        let short_ck = "s123";
        let long_tok = "tok_live_9876543210";
        assert_eq!(mask_seed_secret(short_ck), "****[REDACTED]");
        assert_eq!(mask_seed_secret(long_tok), "tok_...[REDACTED]");

        let mock = MockScriptBuilder::new()
            .push_text("worker", &format!("Leak check: {long_tok}"))
            .write_to(&dir, "mock.json");
        let profile = load_local_dev_profile("software-dev");
        let (ctrl, mut rx, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("sess"),
            profile,
            Some(mock),
            Locale::EnUs,
        ))
        .await
        .expect("spawn");

        let SlashOutcome::Output(summary) = execute_slash_command(
            SlashCommand::Seed(format!(
                "curl 'https://edge.example.test/v1/ping' -b 'sid={short_ck}' -H 'Authorization: Bearer {long_tok}'"
            )),
            &ctrl,
        )
        .await
        .expect("seed")
        else {
            panic!("expected Output");
        };
        assert!(!summary.contains(short_ck), "summary leaked <8 secret");
        assert!(!summary.contains(long_tok), "summary leaked >=8 secret");

        let entry = ctrl
            .blackboard()
            .read(AUTH_SEEDS_BLACKBOARD_KEY)
            .await
            .expect("read")
            .expect("bundle");
        let bundle: AuthSeedBundle = serde_json::from_value(entry.value).expect("deserialize");
        assert_eq!(bundle.cookies.get("sid").map(String::as_str), Some("****[REDACTED]"));
        assert_eq!(
            bundle.auth_headers.get("Authorization").map(String::as_str),
            Some("Bearer tok_...[REDACTED]")
        );

        ctrl.submit_input("inspect token").await.expect("submit");
        let _ = collect_until_idle(&mut rx, 10).await;
        let events = read_events_jsonl(ctrl.log_path());
        let raw = serde_json::to_string(&events).expect("serialize");
        assert!(!raw.contains(long_tok), ">=8 secret must be redacted by SecretRedactor");
        ctrl.shutdown().await.expect("shutdown");
    });
}

#[test]
fn t2_e3_cookie_flag_b_and_header_case_insensitivity() {
    let dir = TestDir::new("e3_b_case");
    let parsed = parse_seed_input(
        "curl 'https://ex.test/api' -b 'sid=cookie_long_12345' -H 'authorization: Bearer lower_bearer_9999' -H 'x-csrf-token: csrf_val_8888'",
        dir.path(),
        Locale::EnUs,
    )
    .expect("parse -b and lowercase headers");

    assert_eq!(parsed.bundle.origin, "https://ex.test");
    assert_eq!(
        parsed.bundle.cookies.get("sid").map(String::as_str),
        Some("cook...[REDACTED]")
    );
    assert_eq!(
        parsed.bundle.auth_headers.get("Authorization").map(String::as_str),
        Some("Bearer lowe...[REDACTED]")
    );
    assert_eq!(
        parsed.bundle.auth_headers.get("X-CSRF-Token").map(String::as_str),
        Some("csrf...[REDACTED]")
    );
    let dump = serde_json::to_string(&parsed.bundle).expect("json");
    for secret in ["cookie_long_12345", "lower_bearer_9999", "csrf_val_8888"] {
        assert!(!dump.contains(secret), "leaked {secret}");
    }
}

#[test]
fn t3_p3_seed_then_fts_history_search_no_secret_leak() {
    run_async(async {
        let dir = TestDir::new("p3_seed_fts");
        let s1 = dir.qioqio_home().join("sessions/s1_checkout");
        let secret = "tok_live_9876543210";
        let mock = MockScriptBuilder::new()
            .push_text("worker", &format!("Checked {secret} checkout webhook status"))
            .write_to(&dir, "mock.json");

        let profile = load_local_dev_profile("software-dev");
        let (ctrl1, mut rx1, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            s1.clone(),
            profile.clone(),
            Some(mock),
            Locale::EnUs,
        ))
        .await
        .expect("spawn s1");

        let _ = execute_slash_command(
            SlashCommand::Seed(format!(
                "curl 'https://pay.example.test/webhook' -H 'Authorization: Bearer {secret}'"
            )),
            &ctrl1,
        )
        .await
        .expect("/seed s1");
        ctrl1
            .submit_input("Investigate checkout webhook")
            .await
            .expect("submit s1");
        let _ = collect_until_idle(&mut rx1, 10).await;
        ctrl1.shutdown().await.expect("shutdown s1");

        // Also seed an unrelated session to verify ranking
        seed_session_events(
            &dir.qioqio_home().join("sessions/s0_other"),
            vec![
                EventPayload::UserInput {
                    content: "Unrelated css styling".to_owned(),
                    metadata: BTreeMap::new(),
                },
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: "Styled".to_owned(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                },
            ],
        )
        .await;

        let (ctrl2, _, _) = InteractiveSessionController::spawn(controller_cfg(
            &dir,
            dir.child("s2_cur"),
            profile,
            None,
            Locale::EnUs,
        ))
        .await
        .expect("spawn s2");

        let SlashOutcome::OpenHistorySearch { hits, .. } =
            execute_slash_command(SlashCommand::History(Some("checkout".to_owned())), &ctrl2)
                .await
                .expect("/history checkout")
        else {
            panic!("expected OpenHistorySearch");
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "s1_checkout");
        assert!(!hits[0].snippet.contains(secret), "FTS snippet leaked secret");
        assert!(!hits[0].first_prompt.contains(secret));

        let SlashOutcome::HistorySynced { entries, .. } = execute_slash_command(
            SlashCommand::Resume(Some(hits[0].session_dir.display().to_string())),
            &ctrl2,
        )
        .await
        .expect("resume s1")
        else {
            panic!("expected HistorySynced");
        };
        for entry in &entries {
            assert!(!entry.content.contains(secret), "resumed transcript leaked secret");
        }
        assert!(tr(Locale::EnUs, TextKey::HistoryEmptyFtsNotice).contains("FTS5"));
        ctrl2.shutdown().await.expect("shutdown s2");
    });
}
