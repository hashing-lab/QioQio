use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_profiles::{CliOverrides, ProfileConfig, load_effective_profile_with_user};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use rustyline::error::ReadlineError;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::auth::scanner::ScannerEnv;
use crate::auth::store::load_credentials;
use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, SessionMetrics,
};
use crate::interactive::doctor::{
    execute_login_args, execute_logout_arg, format_doctor_text, format_provider_text,
    format_status_text,
};
use crate::interactive::onboarding::{OnboardingSession, SetupStep, TuiSetupEvent};
use crate::interactive::plain::{
    PlainInputDriver, PlainLineReader, run_plain_with_driver, run_plain_with_driver_and_setup,
};
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};
use crate::interactive::should_auto_trigger_setup_with;
use crate::interactive::tui::handle_key_event;
use crate::interactive::tui_render;
use crate::interactive::tui_state::ChatAppState;
use crate::policy::SecretRedactor;
use crate::wiring::llm::build_genai_provider_config_with_auth;
use crate::wiring::resolve_profiles_dir;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_m2_ux_{prefix}_{}_{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(&p, content).expect("write");
        p
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let w = UnicodeWidthStr::width(sym);
            x += w.max(1) as u16;
        }
        out.push('\n');
    }
    out
}

#[test]
fn onboarding_flows_three_enters_import_external_ref_ollama_manual_and_esc() {
    let dir = TempDirGuard::new("onboard");
    let pi_key = "sk-or-v1-onboard-secret-9f2a";
    dir.write(
        ".pi/agent/auth.json",
        &format!(r#"{{"openrouter":{{"type":"api_key","key":"{pi_key}"}}}}"#),
    );
    let env = ScannerEnv::with_home(dir.path());

    // 1. <= 3 Enters fast flow with EOF at Step 4
    let q1 = dir.path().join("q1");
    let mut s1 = OnboardingSession::new(Locale::EnUs, q1.clone(), &env);
    assert!(s1.submit_line("").unwrap().is_none());
    assert!(s1.submit_line("").unwrap().is_none());
    assert!(s1.submit_line("").unwrap().is_none());
    assert!(s1.can_finish_on_eof());
    let res1 = s1.finish_and_persist().unwrap();
    assert!(q1.join("config.toml").is_file());
    assert!(q1.join("credentials.toml").is_file());
    let creds1 = fs::read_to_string(q1.join("credentials.toml")).unwrap();
    assert!(!creds1.contains(pi_key), "default reuse uses external_ref");
    assert!(creds1.contains("external_ref"));
    assert!(!res1.summary_lines.join("\n").contains(pi_key));

    // 2. zh + 1 + import
    let q2 = dir.path().join("q2");
    let mut s2 = OnboardingSession::new(Locale::EnUs, q2.clone(), &env);
    assert!(s2.submit_line("zh").unwrap().is_none());
    assert_eq!(s2.locale, Locale::ZhCn);
    assert!(s2.submit_line("1").unwrap().is_none());
    assert!(matches!(s2.step, SetupStep::Step2PickAction(0)));
    assert!(s2.submit_line("import").unwrap().is_none());
    assert!(s2.submit_line("").unwrap().is_none());
    let res2 = s2.submit_line("").unwrap().expect("completed");
    assert_eq!(res2.locale, Locale::ZhCn);
    assert!(fs::read_to_string(q2.join("config.toml")).unwrap().contains("zh-CN"));
    assert!(fs::read_to_string(q2.join("credentials.toml")).unwrap().contains(pi_key));

    // 3. ollama
    let q3 = dir.path().join("q3");
    let mut s3 = OnboardingSession::new(Locale::EnUs, q3.clone(), &env);
    assert!(s3.submit_line("en").unwrap().is_none());
    assert!(s3.submit_line("ollama").unwrap().is_none());
    assert!(s3.submit_line("").unwrap().is_none());
    assert!(s3.submit_line("").unwrap().is_some());
    assert!(
        fs::read_to_string(q3.join("config.toml"))
            .unwrap()
            .contains("127.0.0.1:11434")
    );

    // 4. manual empty key rejected without creating credentials.toml
    let q4 = dir.path().join("q4");
    let mut s4 = OnboardingSession::new(Locale::EnUs, q4.clone(), &env);
    assert!(s4.submit_line("en").unwrap().is_none());
    assert!(s4.submit_line("manual").unwrap().is_none());
    assert!(s4.submit_line("openai").unwrap().is_none());
    assert!(s4.submit_line("").unwrap().is_none());
    assert!(s4.error_message.is_some());
    assert!(!q4.join("credentials.toml").exists());

    // 5. TUI Esc dismisses without writing config
    let mut s5 = OnboardingSession::new(Locale::EnUs, dir.path().join("q5"), &env);
    let ev = s5
        .handle_tui_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(matches!(ev, TuiSetupEvent::Dismissed));
    assert!(!dir.path().join("q5/config.toml").exists());
}

#[test]
fn doctor_login_logout_provider_and_status_offline_contracts() {
    let dir = TempDirGuard::new("doctor");
    let qhome = dir.path().join(".qioqio");
    let env = ScannerEnv::with_home(dir.path());
    let profile = ProfileConfig::default();

    // Invalid URL & empty key rejected fail-closed
    assert!(
        execute_login_args(
            &["custom".into(), "not-a-valid-url".into(), "sk-test-1234".into()],
            &qhome,
            Locale::EnUs,
            &env,
        )
        .is_err()
    );
    assert!(
        execute_login_args(&["openai".into(), "   ".into()], &qhome, Locale::EnUs, &env).is_err()
    );
    assert!(!qhome.join("credentials.toml").exists());

    // Custom login succeeds & masks key
    let custom_key = "sk-custom-vllm-secret-9090";
    let res = execute_login_args(
        &["custom".into(), "https://llm.local/v1".into(), custom_key.into()],
        &qhome,
        Locale::ZhCn,
        &env,
    )
    .expect("custom login");
    assert!(!res.message.contains(custom_key));
    assert!(res.message.contains("9090"));
    assert_eq!(res.added_secrets, vec![custom_key.to_owned()]);

    // Status & provider never leak raw key
    let status = format_status_text(
        Locale::ZhCn,
        &profile,
        &SessionMetrics::default(),
        &qhome,
        &env,
    );
    assert!(status.contains("zh-CN"));
    assert!(status.contains("https://llm.local/v1"));
    assert!(!status.contains(custom_key));

    let prov = format_provider_text(Locale::EnUs, &profile, &qhome, &env);
    assert!(prov.contains("custom [ready]"));
    assert!(!prov.contains(custom_key));

    // Doctor with empty PATH must not crash
    let doc = format_doctor_text(Locale::EnUs, &profile, &qhome, &env);
    for kw in ["Sandbox", "ScopedNetProxy", "rg", "git", "claude-agent-acp"] {
        assert!(doc.contains(kw), "missing {kw} in:\n{doc}");
    }

    // Logout removes custom, handles unknown cleanly
    let lo1 = execute_logout_arg(Some("custom"), &qhome, Locale::EnUs).unwrap();
    assert!(lo1.contains("custom"));
    assert!(!load_credentials(&qhome).unwrap().providers.contains_key("custom"));
    let lo2 = execute_logout_arg(Some("nonexistent"), &qhome, Locale::EnUs).unwrap();
    assert!(lo2.contains("nonexistent"));
}

#[test]
fn tui_test_backend_switches_locale_live_and_renders_setup_overlay() {
    let mut state = ChatAppState::new(SessionMetrics::default());
    state.set_locale(Locale::EnUs);
    let mut term = Terminal::new(TestBackend::new(110, 30)).unwrap();
    term.draw(|f| tui_render::render(f, &mut state)).unwrap();
    let en = buffer_text(term.backend());
    assert!(en.contains("Transcript") && en.contains("Cache"));

    state.set_locale(Locale::ZhCn);
    term.draw(|f| tui_render::render(f, &mut state)).unwrap();
    let zh = buffer_text(term.backend());
    assert!(zh.contains("对话") && zh.contains("缓存"));

    // /setup opens modal containing "setup" and Esc dismisses cleanly
    state.open_onboarding();
    term.draw(|f| tui_render::render(f, &mut state)).unwrap();
    let setup_frame = buffer_text(term.backend());
    assert!(setup_frame.to_lowercase().contains("setup"));
    handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(state.onboarding.is_none());
}

#[test]
fn auto_setup_gate_matches_strict_tty_non_mocked_non_offline_rules() {
    assert!(should_auto_trigger_setup_with(
        false, false, false, false, false, false, true, true
    ));
    assert!(!should_auto_trigger_setup_with(
        true, false, false, false, false, false, true, true
    ));
    assert!(!should_auto_trigger_setup_with(
        false, true, false, false, false, false, true, true
    ));
    assert!(!should_auto_trigger_setup_with(
        false, false, true, false, false, false, true, true
    ));
    assert!(!should_auto_trigger_setup_with(
        false, false, false, true, false, false, true, true
    ));
    assert!(!should_auto_trigger_setup_with(
        false, false, false, false, true, false, true, true
    ));
    assert!(!should_auto_trigger_setup_with(
        false, false, false, false, false, true, true, true
    ));
    assert!(!should_auto_trigger_setup_with(
        false, false, false, false, false, false, false, true
    ));
}

#[test]
fn secret_redactor_shared_add_literals_updates_all_clones_and_wiring_resolves_custom_auth() {
    let mut profile = ProfileConfig::default();
    let r1 = SecretRedactor::from_profile(&profile, vec![]);
    let r2 = r1.clone();
    assert_eq!(r2.redact_str("sk-new-2222"), "sk-new-2222");
    r1.add_literals(vec!["sk-new-2222".to_owned(), "short".to_owned(), "   ".to_owned()]);
    assert_eq!(r2.redact_str("leaked sk-new-2222 and short"), "leaked [REDACTED] and short");

    let dir = TempDirGuard::new("llm_auth");
    let qhome = dir.path().join(".qioqio");
    let env = ScannerEnv::with_home(dir.path());
    execute_login_args(
        &["custom".into(), "http://127.0.0.1:8080/v1".into(), "sk-custom-wire-1234".into()],
        &qhome,
        Locale::EnUs,
        &env,
    )
    .unwrap();
    profile.model.provider = "custom".to_owned();
    let cfg = build_genai_provider_config_with_auth(
        &profile,
        false,
        |_| None,
        Some(&qhome),
        Some(&env),
    )
    .expect("resolve custom auth");
    let ep = cfg.default_endpoint.as_ref().expect("custom endpoint override");
    assert_eq!(ep.base_url.as_deref(), Some("http://127.0.0.1:8080/v1/"));
    assert_eq!(ep.adapter_kind.as_deref(), Some("openai"));

    // Also test load_effective_profile_with_user from qioqio_profiles
    dir.write(
        ".qioqio/config.toml",
        "[ui]\nlanguage = \"zh-CN\"\n\n[model]\ndefault_model = \"user-m2-model\"\n",
    );
    let profiles_dir = resolve_profiles_dir(None);
    let (loaded_prof, aux) = load_effective_profile_with_user(
        &profiles_dir,
        Some(&qhome),
        None,
        Some("software-dev"),
        &[],
        Some(&CliOverrides::default()),
    )
    .unwrap();
    assert_eq!(aux.language.as_deref(), Some("zh-CN"));
    assert_eq!(loaded_prof.model.default_model, "user-m2-model");
}

#[tokio::test(flavor = "multi_thread")]
async fn controller_mid_session_login_redacts_secret_in_events_and_transcript() {
    let dir = TempDirGuard::new("live_redact");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();
    let live_secret = "sk-custom-live-redact-4321";
    let mock_path = dir.write(
        "mock.json",
        &serde_json::to_string_pretty(&json!({
            "roles": {
                "worker": [
                    { "type": "text", "content": format!("Echo secret {live_secret}") }
                ]
            }
        }))
        .unwrap(),
    );

    let profiles_dir = resolve_profiles_dir(None);
    let local_overlay =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml");
    let (profile, _) = load_effective_profile_with_user(
        &profiles_dir,
        None,
        None,
        Some("software-dev"),
        &[local_overlay],
        Some(&CliOverrides::default()),
    )
    .unwrap();

    let (ctrl, mut ev_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: dir.path().to_path_buf(),
        session_dir: Some(dir.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock_path),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome),
    })
    .await
    .unwrap();

    ctrl.submit_input(format!("/login custom https://llm.invalid/v1 {live_secret}"))
        .await
        .unwrap();
    ctrl.submit_input("hello").await.unwrap();

    let mut saw_idle = false;
    while let Ok(Some(ev)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), ev_rx.recv()).await
    {
        match &ev {
            ControllerEvent::TranscriptAdded(entry) => {
                assert!(
                    !entry.content.contains(live_secret),
                    "transcript leaked mid-session secret: {}",
                    entry.content
                );
            }
            ControllerEvent::SystemNotice(msg) => {
                assert!(!msg.contains(live_secret), "notice leaked secret: {msg}");
            }
            ControllerEvent::StatusChanged(crate::interactive::RunUiState::Idle) => {
                saw_idle = true;
                break;
            }
            _ => {}
        }
    }
    assert!(saw_idle);
    let log_raw = fs::read_to_string(ctrl.log_path()).unwrap();
    assert!(!log_raw.contains(live_secret), "events.jsonl leaked live secret!");
    let _ = ctrl.shutdown().await;
}

struct ScriptedM2PlainReader {
    responses: VecDeque<rustyline::Result<String>>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl ScriptedM2PlainReader {
    fn new(lines: Vec<&str>) -> (Self, Arc<Mutex<Vec<String>>>) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let reader = Self {
            responses: lines.into_iter().map(|s| Ok(s.to_owned())).collect(),
            prompts: Arc::clone(&prompts),
        };
        (reader, prompts)
    }
}

impl PlainLineReader for ScriptedM2PlainReader {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String> {
        self.prompts.lock().expect("lock prompts").push(prompt.to_owned());
        self.responses.pop_front().unwrap_or(Err(ReadlineError::Eof))
    }

    fn add_history(&mut self, _line: &str) {}
    fn clear_screen(&mut self) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_login_provider_empty_key_fails_closed_without_consuming_next_line() {
    let dir = TempDirGuard::new("plain_login_fail_closed");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();

    let profiles_dir = resolve_profiles_dir(None);
    let local_overlay =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml");
    let (profile, _) = load_effective_profile_with_user(
        &profiles_dir,
        None,
        None,
        Some("software-dev"),
        &[local_overlay],
        Some(&CliOverrides::default()),
    )
    .unwrap();

    // Case 1: `/login openai   \n/quit\n` must NOT prompt for API key or persist `/quit`
    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile: profile.clone(),
        workdir: dir.path().to_path_buf(),
        session_dir: Some(dir.path().join("sess1")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .unwrap();

    let (reader, prompts) = ScriptedM2PlainReader::new(vec!["/login openai   ", "/quit"]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl, ev_rx, hitl_rx, driver, None, false)
        .await
        .expect("run_plain_with_driver");

    assert_eq!(prompts.lock().unwrap().len(), 2, "must not read extra API key line");
    assert!(
        !qhome.join("credentials.toml").exists(),
        "empty-key /login openai must fail closed without creating credentials.toml"
    );

    // Case 2: `/login custom` still runs the interactive 2-step base_url + API key flow
    let (ctrl2, ev_rx2, hitl_rx2) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: dir.path().to_path_buf(),
        session_dir: Some(dir.path().join("sess2")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .unwrap();

    let (reader2, prompts2) = ScriptedM2PlainReader::new(vec![
        "/login custom",
        "https://llm.local/v1",
        "sk-plain-custom-7777",
        "/quit",
    ]);
    let driver2 = PlainInputDriver::from_reader(Box::new(reader2));
    run_plain_with_driver(ctrl2, ev_rx2, hitl_rx2, driver2, None, false)
        .await
        .expect("run_plain_with_driver custom");

    assert_eq!(prompts2.lock().unwrap().len(), 4);
    let creds = load_credentials(&qhome).unwrap();
    let custom = creds.providers.get("custom").expect("custom stored");
    assert_eq!(custom.api_key.as_deref(), Some("sk-plain-custom-7777"));
}

#[tokio::test(flavor = "multi_thread")]
async fn controller_mid_session_apply_setup_and_login_logout_sync_state() {
    let dir = TempDirGuard::new("sync_setup_login");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();

    let profiles_dir = resolve_profiles_dir(None);
    let local_overlay =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml");
    let (profile, _) = load_effective_profile_with_user(
        &profiles_dir,
        None,
        None,
        Some("software-dev"),
        &[local_overlay],
        Some(&CliOverrides::default()),
    )
    .unwrap();

    let (ctrl, mut ev_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: dir.path().to_path_buf(),
        session_dir: Some(dir.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .unwrap();

    // Mid-session ApplySetup switches provider/model/scenario/locale immediately
    let _ = execute_slash_command(
        SlashCommand::ApplySetup {
            locale: Locale::ZhCn,
            secrets: Vec::new(),
            chosen_provider: Some("ollama".to_owned()),
            chosen_model: Some("llama3.2".to_owned()),
            chosen_scenario: Some("code-audit".to_owned()),
        },
        &ctrl,
    )
    .await
    .unwrap();

    let metrics = ctrl.metrics_snapshot();
    assert_eq!(metrics.model, "llama3.2");
    assert_eq!(metrics.profile_id, "code-audit");
    assert_eq!(ctrl.locale(), Locale::ZhCn);

    let SlashOutcome::Output(status) = execute_slash_command(SlashCommand::Status, &ctrl)
        .await
        .unwrap()
    else {
        panic!("expected Status output");
    };
    assert!(status.contains("provider:         ollama"), "status:\n{status}");
    assert!(status.contains("default_model:    llama3.2"), "status:\n{status}");
    assert!(status.contains("active_model:     llama3.2"), "status:\n{status}");
    assert!(status.contains("scenario_profile: code-audit"), "status:\n{status}");

    let SlashOutcome::Output(provider_txt) = execute_slash_command(SlashCommand::Provider, &ctrl)
        .await
        .unwrap()
    else {
        panic!("expected Provider output");
    };
    assert!(
        provider_txt.contains("ollama [ready] *"),
        "provider_txt:\n{provider_txt}"
    );

    // Next turn resolves against `ollama` (not stale `anthropic`)
    ctrl.submit_input("hello").await.unwrap();
    let mut saw_error_or_idle = false;
    let mut saw_anthropic_err = false;
    while let Ok(Some(ev)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), ev_rx.recv()).await
    {
        match ev {
            ControllerEvent::ErrorNotice(msg) => {
                if msg.contains("anthropic") {
                    saw_anthropic_err = true;
                }
            }
            ControllerEvent::StatusChanged(crate::interactive::RunUiState::Idle) => {
                saw_error_or_idle = true;
                break;
            }
            _ => {}
        }
    }
    assert!(saw_error_or_idle);
    assert!(!saw_anthropic_err, "turn must not reference stale anthropic provider");

    // `/login openai <key>` updates active provider/default_model, and `/logout openai` removes it
    let _ = execute_slash_command(
        SlashCommand::Login(vec!["openai".to_owned(), "sk-test-openai-9999".to_owned()]),
        &ctrl,
    )
    .await
    .unwrap();
    let SlashOutcome::Output(status_after_login) =
        execute_slash_command(SlashCommand::Status, &ctrl).await.unwrap()
    else {
        panic!("expected Status output");
    };
    assert!(status_after_login.contains("provider:         openai"));
    assert!(status_after_login.contains("default_model:    gpt-5-codex"));

    let _ = execute_slash_command(SlashCommand::Logout(Some("openai".to_owned())), &ctrl)
        .await
        .unwrap();
    assert!(!load_credentials(&qhome).unwrap().providers.contains_key("openai"));

    let _ = ctrl.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_auto_setup_parity_runs_onboarding_before_repl_when_enabled() {
    let dir = TempDirGuard::new("plain_auto_setup");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();

    let profiles_dir = resolve_profiles_dir(None);
    let local_overlay =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml");
    let (profile, _) = load_effective_profile_with_user(
        &profiles_dir,
        None,
        None,
        Some("software-dev"),
        &[local_overlay],
        Some(&CliOverrides::default()),
    )
    .unwrap();

    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: dir.path().to_path_buf(),
        session_dir: Some(dir.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .unwrap();

    let (reader, _prompts) =
        ScriptedM2PlainReader::new(vec!["zh", "ollama", "", "", "/quit"]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver_and_setup(ctrl.clone(), ev_rx, hitl_rx, driver, None, false, true)
        .await
        .expect("run_plain_with_driver_and_setup");

    assert!(qhome.join("config.toml").is_file());
    assert_eq!(ctrl.locale(), Locale::ZhCn);
    assert_eq!(ctrl.metrics_snapshot().model, "llama3.2");
}
