use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardLayer, BlackboardQuery, BlackboardStore, CoreResult,
    EventPayload, InMemoryBlackboardStore, IntentClaim,
};
use serde_json::json;

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, SessionMetrics,
};
use crate::interactive::plain::{PlainInputDriver, PlainLineReader, run_plain_with_driver};
use crate::interactive::seed::{
    AUTH_SEEDS_BLACKBOARD_KEY, AuthSeedBundle, SeedSourceKind, apply_auth_seed,
    apply_auth_seed_with_sync_cb, mask_seed_secret, parse_seed_input, redact_all_secrets,
};
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use crate::interactive::tests::{
    TempDirGuard, collect_until_idle, load_local_test_profile, write_mock_script,
};
use crate::interactive::tui::{TuiAction, handle_key_event};
use crate::interactive::tui_state::ChatAppState;

type SharedLines = Arc<Mutex<Vec<String>>>;

struct ScriptedPlainReader {
    responses: VecDeque<rustyline::Result<String>>,
    prompts: SharedLines,
    history: SharedLines,
}

impl ScriptedPlainReader {
    fn new(responses: Vec<rustyline::Result<String>>) -> (Self, SharedLines, SharedLines) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let history = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                responses: responses.into(),
                prompts: Arc::clone(&prompts),
                history: Arc::clone(&history),
            },
            prompts,
            history,
        )
    }
}

impl PlainLineReader for ScriptedPlainReader {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String> {
        self.prompts.lock().expect("lock").push(prompt.to_owned());
        self.responses
            .pop_front()
            .unwrap_or(Err(rustyline::error::ReadlineError::Eof))
    }

    fn add_history(&mut self, line: &str) {
        self.history.lock().expect("lock").push(line.to_owned());
    }

    fn clear_screen(&mut self) {}
}

struct OrderedRecordingBlackboard {
    inner: InMemoryBlackboardStore,
    trace: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl BlackboardStore for OrderedRecordingBlackboard {
    async fn read(&self, key: &str) -> CoreResult<Option<BlackboardEntry>> {
        self.inner.read(key).await
    }

    async fn write(&self, entry: BlackboardEntry) -> CoreResult<u64> {
        self.trace
            .lock()
            .expect("lock")
            .push(format!("blackboard.write:{}", entry.key));
        self.inner.write(entry).await
    }

    async fn delete(&self, key: &str, author: &AgentId) -> CoreResult<bool> {
        self.inner.delete(key, author).await
    }

    async fn list(&self, query: BlackboardQuery) -> CoreResult<Vec<BlackboardEntry>> {
        self.inner.list(query).await
    }

    async fn claim_intent(&self, claim: IntentClaim) -> CoreResult<bool> {
        self.inner.claim_intent(claim).await
    }

    async fn release_intent(&self, key: &str, owner: &AgentId) -> CoreResult<bool> {
        self.inner.release_intent(key, owner).await
    }

    async fn list_intents(&self) -> CoreResult<Vec<IntentClaim>> {
        self.inner.list_intents().await
    }
}

#[test]
fn mask_seed_secret_and_redact_all_secrets_cover_short_and_long_tokens() {
    assert_eq!(mask_seed_secret(""), "");
    assert_eq!(mask_seed_secret("abc"), "****[REDACTED]");
    assert_eq!(mask_seed_secret("t0k_5"), "****[REDACTED]");
    assert_eq!(mask_seed_secret("1234567"), "****[REDACTED]");
    assert_eq!(mask_seed_secret("12345678"), "12...[REDACTED]");
    assert_eq!(mask_seed_secret("12345678901"), "12...[REDACTED]");
    assert_eq!(mask_seed_secret("ab12cdef9876"), "ab12...[REDACTED]");

    let out = redact_all_secrets(
        "short=t0k_5 and long=sk-live-secret-998877",
        &["t0k_5".into(), "sk-live-secret-998877".into()],
    );
    assert!(!out.contains("t0k_5"));
    assert!(!out.contains("sk-live-secret-998877"));
    assert_eq!(out, "short=[REDACTED] and long=[REDACTED]");
}

#[test]
fn har_1_2_parser_extracts_origins_headers_cookies_routes_and_masks_all_secrets() {
    let ws = TempDirGuard::new("r3_har_parse");
    let sub = ws.path().join("captures");
    std::fs::create_dir_all(&sub).expect("create captures dir");
    let har_path = sub.join("auth_flow.har");

    let short_csrf = "c5_rt";
    let short_cookie = "s9";
    let long_cookie = "ab12cdef987654321";
    let long_bearer = "eyJhbGciOiJIUzI1NiJ9.super_secret_payload";
    let long_apikey = "ak_live_998877665544";
    let query_tok = "qt_secret_12345";

    let har_json = json!({
        "log": {
            "version": "1.2",
            "entries": [
                {
                    "request": {
                        "method": "POST",
                        "url": format!("https://api.example.com/v1/login?next=/home&token={query_tok}"),
                        "headers": [
                            {"name": "content-type", "value": "application/json"},
                            {"name": "authorization", "value": format!("Bearer {long_bearer}")},
                            {"name": "x-csrf-token", "value": short_csrf},
                            {"name": "Cookie", "value": format!("session_id={long_cookie}; mini={short_cookie}")}
                        ],
                        "cookies": [
                            {"name": "extra_sid", "value": "ex_9988776655"}
                        ]
                    }
                },
                {
                    "request": {
                        "method": "GET",
                        "url": "https://cdn.example.com:8443/v2/profile?fields=id,email",
                        "headers": [
                            {"name": "X-API-Key", "value": long_apikey}
                        ]
                    }
                }
            ]
        }
    });
    std::fs::write(&har_path, har_json.to_string()).expect("write har");

    // Relative path with surrounding quotes
    let parsed_rel = parse_seed_input("'captures/auth_flow.har'", ws.path(), Locale::EnUs)
        .expect("parse relative HAR");
    assert_eq!(parsed_rel.bundle.source_kind, SeedSourceKind::HarFile);
    assert_eq!(parsed_rel.bundle.origin, "https://api.example.com");
    assert_eq!(
        parsed_rel.bundle.origins,
        vec![
            "https://api.example.com".to_owned(),
            "https://cdn.example.com:8443".to_owned()
        ]
    );
    assert_eq!(
        parsed_rel.bundle.auth_headers.get("Authorization").map(String::as_str),
        Some("Bearer eyJh...[REDACTED]")
    );
    assert_eq!(
        parsed_rel.bundle.auth_headers.get("X-CSRF-Token").map(String::as_str),
        Some("****[REDACTED]")
    );
    assert_eq!(
        parsed_rel.bundle.auth_headers.get("X-API-Key").map(String::as_str),
        Some("ak_l...[REDACTED]")
    );
    assert_eq!(
        parsed_rel.bundle.cookies.get("session_id").map(String::as_str),
        Some("ab12...[REDACTED]")
    );
    assert_eq!(
        parsed_rel.bundle.cookies.get("mini").map(String::as_str),
        Some("****[REDACTED]")
    );
    assert!(!parsed_rel.bundle.auth_headers.contains_key("Content-Type"));
    assert_eq!(parsed_rel.bundle.routes.len(), 2);
    assert_eq!(parsed_rel.bundle.routes[0].method, "POST");
    assert_eq!(parsed_rel.bundle.routes[0].path, "/v1/login");
    assert_eq!(
        parsed_rel.bundle.routes[0].query_keys,
        vec!["next".to_owned(), "token".to_owned()]
    );
    assert!(parsed_rel.short_secret_count >= 2);
    assert!(parsed_rel.raw_secrets.contains(&short_csrf.to_owned()));
    assert!(parsed_rel.raw_secrets.contains(&short_cookie.to_owned()));
    assert!(parsed_rel.raw_secrets.contains(&long_cookie.to_owned()));
    assert!(parsed_rel.raw_secrets.contains(&long_bearer.to_owned()));
    assert!(parsed_rel.raw_secrets.contains(&query_tok.to_owned()));

    let dumped = serde_json::to_string(&parsed_rel.bundle).expect("serialize bundle");
    for secret in [short_csrf, short_cookie, long_cookie, long_bearer, long_apikey, query_tok] {
        assert!(!dumped.contains(secret), "raw secret leaked in bundle: {secret}");
    }

    // Absolute path
    let parsed_abs =
        parse_seed_input(&har_path.display().to_string(), ws.path(), Locale::ZhCn)
            .expect("parse absolute HAR");
    assert_eq!(parsed_abs.bundle.origin, parsed_rel.bundle.origin);
}

#[test]
fn curl_parser_handles_single_line_and_multiline_continuations() {
    let ws = TempDirGuard::new("r3_curl_parse");

    let single = "curl -X PUT --url=https://auth.internal:9000/api/session?tab=keys \
        -H 'authorization: Bearer tok_single_123456' -b 'sid=ck_s5'";
    let p1 = parse_seed_input(single, ws.path(), Locale::EnUs).expect("parse single curl");
    assert_eq!(p1.bundle.source_kind, SeedSourceKind::CurlCommand);
    assert_eq!(p1.bundle.origin, "https://auth.internal:9000");
    assert_eq!(p1.bundle.routes[0].method, "PUT");
    assert_eq!(p1.bundle.routes[0].path, "/api/session");
    assert_eq!(p1.bundle.routes[0].query_keys, vec!["tab".to_owned()]);
    assert_eq!(
        p1.bundle.auth_headers.get("Authorization").map(String::as_str),
        Some("Bearer tok_...[REDACTED]")
    );
    assert_eq!(
        p1.bundle.cookies.get("sid").map(String::as_str),
        Some("****[REDACTED]")
    );

    let multiline_get = "CURL -sSL -G \"https://api.acme.test/v1/orders?page=2\" \\\n  \
        -H \"x-xsrf-token: xsrf_1234567890\" \\\r\n  \
        -H $'x-api-key: short_k' \\\n  \
        --cookie \"session_id=ab12cdef9876; flag=1\" \\\n  \
        --data-raw 'q=test'";
    let p2 = parse_seed_input(multiline_get, ws.path(), Locale::EnUs).expect("parse multiline get");
    assert_eq!(p2.bundle.routes[0].method, "GET");

    let multiline_post = "curl -sSL 'https://api.acme.test/v1/orders?page=2' \\\n  \
        -H \"x-xsrf-token: xsrf_1234567890\" \\\r\n  \
        -H $'x-api-key: short_k' \\\n  \
        --cookie \"session_id=ab12cdef9876; flag=v1\" \\\n  \
        --data-raw '{\"ok\":true}'";
    let p3 = parse_seed_input(multiline_post, ws.path(), Locale::EnUs).expect("parse multiline post");
    assert_eq!(p3.bundle.routes[0].method, "POST");
    assert_eq!(
        p3.bundle.auth_headers.get("X-XSRF-Token").map(String::as_str),
        Some("xsrf...[REDACTED]")
    );
    assert_eq!(
        p3.bundle.auth_headers.get("X-API-Key").map(String::as_str),
        Some("****[REDACTED]")
    );
    assert_eq!(
        p3.bundle.cookies.get("session_id").map(String::as_str),
        Some("ab12...[REDACTED]")
    );
    assert_eq!(
        p3.bundle.cookies.get("flag").map(String::as_str),
        Some("****[REDACTED]")
    );
    assert!(p3.raw_secrets.contains(&"short_k".to_owned()));
    assert!(p3.raw_secrets.contains(&"v1".to_owned()));
    assert!(p3.raw_secrets.contains(&"xsrf_1234567890".to_owned()));
}

#[tokio::test]
async fn apply_auth_seed_registers_secrets_before_blackboard_write_and_masks_summary() {
    let ws = TempDirGuard::new("r3_cb_order");
    let trace = Arc::new(Mutex::new(Vec::new()));
    let bb = OrderedRecordingBlackboard {
        inner: InMemoryBlackboardStore::new(),
        trace: Arc::clone(&trace),
    };
    let registered_capture: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let short_tok = "t0k_5";
    let long_tok = "sk-live-secret-token-998877";
    let cmd = format!(
        "curl -X POST https://vault.example.com/auth -H 'X-Token: {short_tok}' -H 'Authorization: Bearer {long_tok}'"
    );

    let trace_cb = Arc::clone(&trace);
    let reg_cb = Arc::clone(&registered_capture);
    let report = apply_auth_seed_with_sync_cb(&cmd, ws.path(), Locale::ZhCn, &bb, &|secrets| {
        trace_cb.lock().expect("lock").push("register_secrets".to_owned());
        *reg_cb.lock().expect("lock") = secrets;
    })
    .await
    .expect("apply_auth_seed");

    let recorded_trace = trace.lock().expect("lock").clone();
    assert_eq!(
        recorded_trace,
        vec![
            "register_secrets".to_owned(),
            format!("blackboard.write:{AUTH_SEEDS_BLACKBOARD_KEY}")
        ]
    );
    let reg = registered_capture.lock().expect("lock").clone();
    assert!(reg.contains(&short_tok.to_owned()));
    assert!(reg.contains(&long_tok.to_owned()));
    assert_eq!(report.registered_secret_count, 1);
    assert_eq!(report.masked_secret_count, 2);
    assert!(!report.summary.contains(short_tok));
    assert!(!report.summary.contains(long_tok));
    assert!(report.summary.contains("core:auth_seeds"));

    let entry = bb
        .read(AUTH_SEEDS_BLACKBOARD_KEY)
        .await
        .expect("bb read")
        .expect("entry present");
    assert_eq!(entry.layer, BlackboardLayer::Core);
    let stored_json = entry.value.to_string();
    assert!(!stored_json.contains(short_tok));
    assert!(!stored_json.contains(long_tok));
    let bundle: AuthSeedBundle = serde_json::from_value(entry.value).expect("deserialize bundle");
    assert_eq!(bundle.origin, "https://vault.example.com");

    // Also verify async apply_auth_seed directly
    let bb2 = InMemoryBlackboardStore::new();
    let r2 = apply_auth_seed(&cmd, ws.path(), Locale::EnUs, &bb2, |_| async {}).await;
    assert!(r2.is_ok());
}

#[test]
fn bilingual_seed_errors_never_echo_raw_credentials() {
    let ws = TempDirGuard::new("r3_errors");
    std::fs::write(ws.path().join("bad.har"), "{not-valid-json").expect("write bad har");
    std::fs::write(
        ws.path().join("empty.har"),
        r#"{"log":{"version":"1.2","entries":[{"request":{"method":"GET","url":"data:text/plain,hi"}}]}}"#,
    )
    .expect("write empty har");

    for locale in [Locale::EnUs, Locale::ZhCn] {
        assert_eq!(
            parse_seed_input("   ", ws.path(), locale).unwrap_err(),
            tr(locale, TextKey::SeedUsage)
        );
        let missing = parse_seed_input("does_not_exist.har", ws.path(), locale).unwrap_err();
        assert!(missing.contains("does_not_exist.har"));

        let missing_cjk = parse_seed_input("中文捕获.har", ws.path(), locale).unwrap_err();
        assert!(missing_cjk.contains("中文捕获.har"));

        let bad_json = parse_seed_input("bad.har", ws.path(), locale).unwrap_err();
        assert!(bad_json.contains("bad.har"));

        let no_entries = parse_seed_input("empty.har", ws.path(), locale).unwrap_err();
        assert_eq!(no_entries, tr(locale, TextKey::SeedHarNoValidEntriesErr));

        let bad_curl = parse_seed_input("curl -H 'Cookie: sid=secret1234'", ws.path(), locale)
            .unwrap_err();
        assert!(!bad_curl.contains("secret1234"));

        let bad_url = parse_seed_input(
            "curl -H 'Authorization: Bearer raw_tok_999' ftp://user:raw_pass_999@badhost/path?token=qsec",
            ws.path(),
            locale,
        )
        .unwrap_err();
        assert!(!bad_url.contains("raw_tok_999"));
        assert!(!bad_url.contains("raw_pass_999"));
        assert!(!bad_url.contains("qsec"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_seed_slash_writes_blackboard_emits_mutation_and_redacts_downstream_turns() {
    let ws = TempDirGuard::new("r3_ctrl_e2e");
    let short_secret = "s_5ch";
    let long_secret = "sk-live-controller-secret-778899";

    let mock_path = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "responses": [
                {"content": format!("Echoing secrets: {long_secret} and done")}
            ]
        }),
    );
    let profile = load_local_test_profile(&[]);
    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock_path),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn controller");

    let curl_arg = format!(
        "curl -X POST 'https://api.service.local/v1/items' -H 'X-CSRF-Token: {short_secret}' -b 'session={long_secret}'"
    );
    let SlashOutcome::Output(summary) = execute_slash_command(SlashCommand::Seed(curl_arg), &ctrl)
        .await
        .expect("execute /seed")
    else {
        panic!("expected SlashOutcome::Output");
    };
    assert!(summary.contains("core:auth_seeds"));
    assert!(!summary.contains(short_secret));
    assert!(!summary.contains(long_secret));

    let bb_entry = ctrl
        .blackboard()
        .read(AUTH_SEEDS_BLACKBOARD_KEY)
        .await
        .expect("bb read")
        .expect("core:auth_seeds present");
    let bb_str = bb_entry.value.to_string();
    assert!(!bb_str.contains(short_secret));
    assert!(!bb_str.contains(long_secret));

    let events = ctrl.event_log().all_events().await.expect("all_events");
    assert!(events.iter().any(|ev| matches!(
        &ev.payload,
        EventPayload::BlackboardMutation { key, layer: BlackboardLayer::Core, .. } if key == AUTH_SEEDS_BLACKBOARD_KEY
    )));
    assert!(!events.iter().any(|ev| matches!(&ev.payload, EventPayload::UserInput { .. })));

    // Trigger downstream LLM turn that attempts to echo the >= 8 char secret
    ctrl.submit_input("report status").await.expect("submit turn");
    let turn_events = collect_until_idle(&mut event_rx, 10).await;
    for ev in &turn_events {
        match ev {
            ControllerEvent::TranscriptAdded(entry) => {
                assert!(!entry.content.contains(long_secret));
                assert!(!entry.content.contains(short_secret));
            }
            ControllerEvent::SystemNotice(msg) | ControllerEvent::ErrorNotice(msg) => {
                assert!(!msg.contains(long_secret));
                assert!(!msg.contains(short_secret));
            }
            _ => {}
        }
    }

    let raw_events_log = std::fs::read_to_string(ctrl.log_path()).expect("read events.jsonl");
    assert!(!raw_events_log.contains(long_secret));
    assert!(!raw_events_log.contains(short_secret));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tui_slash_composer_paste_pill_expands_and_executes_seed_without_leak() {
    let ws = TempDirGuard::new("r3_tui_paste");
    let profile = load_local_test_profile(&[]);
    let (ctrl, _event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn controller");

    let mut state = ChatAppState::new(SessionMetrics::default());
    state.set_workdir(ws.path().to_path_buf());
    state.set_locale(Locale::EnUs);

    // 1. Type "/" -> opens slash_composer_linked palette
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    assert!(state.palette.as_ref().is_some_and(|p| p.slash_composer_linked));

    // 2. Type "seed" and press Tab -> completes to "/seed "
    for ch in ['s', 'e', 'e', 'd'] {
        let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(state.input, "/seed ");

    // 3. Paste a >= 5-line curl command (creates a PastePill!)
    let short_tok = "tui_5";
    let long_tok = "tui-secret-bearer-token-445566";
    let pasted_curl = format!(
        "curl -X POST 'https://tui.example.com/v1/token' \\\n  \
         -H 'Authorization: Bearer {long_tok}' \\\n  \
         -H 'X-CSRF-Token: {short_tok}' \\\n  \
         -b 'sid=ck_tui_99887766' \\\n  \
         --data-raw '{{\"grant\":\"client\"}}'"
    );
    state.handle_bracketed_paste(&pasted_curl);
    assert_eq!(state.paste_pills.len(), 1);

    // 4. Press Enter under slash_composer_linked -> expands PastePill cleanly!
    let action = handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(state.paste_pills.is_empty());
    let TuiAction::SubmitInput(submitted) = action else {
        panic!("expected TuiAction::SubmitInput, got {action:?}");
    };
    assert!(submitted.starts_with("/seed curl "));
    assert!(submitted.contains(long_tok));

    let cmd = crate::interactive::slash::parse_slash_command_localized(&submitted, state.locale)
        .expect("parse")
        .expect("slash cmd");
    let SlashOutcome::Output(out) = execute_slash_command(cmd, &ctrl)
        .await
        .expect("execute /seed")
    else {
        panic!("expected SlashOutcome::Output");
    };
    assert!(out.contains("core:auth_seeds"));
    assert!(!out.contains(short_tok));
    assert!(!out.contains(long_tok));

    // 5. Verify Esc under slash_composer_linked also clears paste_pills
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    state.handle_bracketed_paste(&pasted_curl);
    assert_eq!(state.paste_pills.len(), 1);
    let _ = handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(state.paste_pills.is_empty());
    assert!(state.input.is_empty());

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_repl_supports_seed_multiline_backslash_continuation_without_history_leak() {
    let ws = TempDirGuard::new("r3_plain_seed");
    let profile = load_local_test_profile(&[]);
    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn controller");

    let secret_cookie = "plain_ck_secret_887766";
    let secret_short = "p_s5";
    let (reader, prompts, history) = ScriptedPlainReader::new(vec![
        Ok("/seed curl 'https://plain.example.com/api/me' \\".to_owned()),
        Ok(format!("  -H 'X-CSRF-Token: {secret_short}' \\")),
        Ok(format!("  -b 'session_id={secret_cookie}'")),
        // Also test Interrupted mid-continuation does not leak line 2 into history/LLM
        Ok("/seed curl 'https://plain.example.com/abort' \\".to_owned()),
        Err(rustyline::error::ReadlineError::Interrupted),
        Ok("/quit".to_owned()),
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, true)
        .await
        .expect("run_plain_with_driver");

    let captured_prompts = prompts.lock().expect("lock").clone();
    assert!(captured_prompts.iter().any(|p| p == "... "));
    let captured_history = history.lock().expect("lock").clone();
    assert!(captured_history.is_empty(), "slash /seed must not enter history: {captured_history:?}");

    let entry = ctrl
        .blackboard()
        .read(AUTH_SEEDS_BLACKBOARD_KEY)
        .await
        .expect("bb read")
        .expect("core:auth_seeds written");
    let stored = entry.value.to_string();
    assert!(!stored.contains(secret_cookie));
    assert!(!stored.contains(secret_short));

    let events = ctrl.event_log().all_events().await.expect("all_events");
    assert!(!events.iter().any(|ev| matches!(&ev.payload, EventPayload::UserInput { .. })));

    let raw_log = std::fs::read_to_string(ctrl.log_path()).expect("read events.jsonl");
    assert!(!raw_log.contains(secret_cookie));
    assert!(!raw_log.contains(secret_short));
}
