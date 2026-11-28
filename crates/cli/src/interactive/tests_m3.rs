use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_core::{EventPayload, ReasoningEffort};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use rustyline::error::ReadlineError;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerConfig, InteractiveSessionController, SessionMetrics,
};
use crate::interactive::palette::{PaletteMode, PaletteState};
use crate::interactive::plain::{PlainInputDriver, PlainLineReader, run_plain_with_driver};
use crate::interactive::settings_nl::parse_nl_settings_instruction;
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command_localized};
use crate::interactive::tests::{collect_until_idle, load_local_test_profile, write_mock_script};
use crate::interactive::tui::{TuiAction, handle_key_event};
use crate::interactive::tui_render;
use crate::interactive::tui_state::ChatAppState;

struct M3TempDir(PathBuf);

impl M3TempDir {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_m3_{prefix}_{}_{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for M3TempDir {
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

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

struct ScriptedM3PlainReader {
    responses: VecDeque<rustyline::Result<String>>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl ScriptedM3PlainReader {
    fn new(lines: Vec<&str>) -> (Self, Arc<Mutex<Vec<String>>>) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let reader = Self {
            responses: lines.into_iter().map(|s| Ok(s.to_owned())).collect(),
            prompts: Arc::clone(&prompts),
        };
        (reader, prompts)
    }
}

impl PlainLineReader for ScriptedM3PlainReader {
    fn read_line(&mut self, prompt: &str) -> rustyline::Result<String> {
        self.prompts.lock().expect("lock prompts").push(prompt.to_owned());
        self.responses.pop_front().unwrap_or(Err(ReadlineError::Eof))
    }

    fn add_history(&mut self, _line: &str) {}
    fn clear_screen(&mut self) {}
}

#[test]
fn palette_widget_fuzzy_en_zh_m08_pi_and_short_terminal_render() {
    for mode in [
        PaletteMode::CommandPalette,
        PaletteMode::SettingsConsole,
        PaletteMode::PluginsConsole,
        PaletteMode::ModelPicker,
        PaletteMode::ProviderPicker,
        PaletteMode::EffortPicker,
        PaletteMode::FilePicker,
        PaletteMode::SessionPicker,
        PaletteMode::RewindTimeline,
    ] {
        let p = PaletteState::for_mode(mode);
        assert_eq!(p.mode(), mode);
    }

    let mut state = ChatAppState::new(SessionMetrics {
        profile_id: "software-dev".to_owned(),
        role: "worker".to_owned(),
        model: "claude-sonnet-4-5".to_owned(),
        ..SessionMetrics::default()
    });
    state.set_locale(Locale::ZhCn);

    // Ctrl+K opens CommandPalette; Backspace on empty query is safe no-op; Esc closes.
    assert_eq!(handle_key_event(&mut state, ctrl('k')), TuiAction::Redraw);
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::CommandPalette));
    assert!(state.is_palette_open());
    assert_eq!(handle_key_event(&mut state, KeyCode::Backspace.into()), TuiAction::Redraw);
    assert_eq!(handle_key_event(&mut state, key(KeyCode::Esc)), TuiAction::Redraw);
    assert!(!state.is_palette_open());

    // Typing '/' on empty composer opens composer-linked CommandPalette; deleting '/' closes it.
    assert_eq!(handle_key_event(&mut state, key(KeyCode::Char('/'))), TuiAction::Redraw);
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::CommandPalette));
    assert_eq!(state.input, "/");
    assert_eq!(handle_key_event(&mut state, key(KeyCode::Backspace)), TuiAction::Redraw);
    assert!(!state.is_palette_open());
    assert!(state.input.is_empty());

    // Bilingual fuzzy search: "回退" -> /rewind, "设置" -> /settings, "/m08" -> m08_clean_critic, "/pi" -> acp:pi_agent
    handle_key_event(&mut state, ctrl('k'));
    for ch in "回退".chars() {
        handle_key_event(&mut state, key(KeyCode::Char(ch)));
    }
    let mut term_small = Terminal::new(TestBackend::new(60, 18)).expect("60x18 terminal");
    term_small.draw(|f| tui_render::render(f, &mut state)).expect("draw zh rewind");
    let txt_rewind = buffer_text(term_small.backend());
    assert!(txt_rewind.contains("/rewind"), "missing /rewind for 回退:\n{txt_rewind}");

    handle_key_event(&mut state, key(KeyCode::Esc));
    handle_key_event(&mut state, ctrl('k'));
    for ch in "设置".chars() {
        handle_key_event(&mut state, key(KeyCode::Char(ch)));
    }
    term_small.draw(|f| tui_render::render(f, &mut state)).expect("draw zh settings");
    let txt_settings = buffer_text(term_small.backend());
    assert!(txt_settings.contains("/settings"), "missing /settings for 设置:\n{txt_settings}");

    // Empty search results render safely without panic on navigation/enter
    handle_key_event(&mut state, key(KeyCode::Esc));
    handle_key_event(&mut state, ctrl('k'));
    for ch in "zzzz_nonexistent_xyz".chars() {
        handle_key_event(&mut state, key(KeyCode::Char(ch)));
    }
    handle_key_event(&mut state, key(KeyCode::Down));
    handle_key_event(&mut state, key(KeyCode::Up));
    term_small.draw(|f| tui_render::render(f, &mut state)).expect("draw empty matches");
    handle_key_event(&mut state, key(KeyCode::Esc));

    // "/m08" + Enter toggles m08_clean_critic
    for ch in "/m08".chars() {
        handle_key_event(&mut state, key(KeyCode::Char(ch)));
    }
    let act_m08 = handle_key_event(&mut state, key(KeyCode::Enter));
    assert_eq!(act_m08, TuiAction::SubmitInput("/settings set m08_clean_critic false".to_owned()));

    // "/pi" + Enter switches worker executor to acp:pi_agent
    for ch in "/pi".chars() {
        handle_key_event(&mut state, key(KeyCode::Char(ch)));
    }
    let act_pi = handle_key_event(&mut state, key(KeyCode::Enter));
    assert_eq!(act_pi, TuiAction::SubmitInput("/settings set worker_executor acp:pi_agent".to_owned()));

    // SettingsConsole renders 3 sections + Live/Reset Prefix badges safely on 60x18
    state.set_locale(Locale::EnUs);
    state.open_settings_console();
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::SettingsConsole));
    term_small.draw(|f| tui_render::render(f, &mut state)).expect("draw settings console");
    let console_txt = buffer_text(term_small.backend());
    assert!(console_txt.contains("General"), "missing General section:\n{console_txt}");
    assert!(console_txt.contains("Live"), "missing Live badge:\n{console_txt}");
}

#[test]
fn model_picker_left_right_enter_ctrl_s_ctrl_p_and_custom_input() {
    let dir = M3TempDir::new("model_picker");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();
    fs::write(
        qhome.join("config.toml"),
        r#"[model]
default_model = "claude-sonnet-4-5"
reasoning_effort = "medium"

[roles.worker]
model = "claude-sonnet-4-5"

[ux]
recent_models = ["claude-sonnet-4-5", "gpt-5.2-codex", "deepseek-chat"]
"#,
    )
    .unwrap();

    let mut state = ChatAppState::new(SessionMetrics {
        model: "claude-sonnet-4-5".to_owned(),
        ..SessionMetrics::default()
    });
    state.set_qioqio_home(qhome.clone());

    // Ctrl+P cycles recent_models; empty recent_models is a safe no-op
    let mut empty_state = ChatAppState::new(SessionMetrics::default());
    assert_eq!(handle_key_event(&mut empty_state, ctrl('p')), TuiAction::Redraw);
    assert!(empty_state.metrics().model.is_empty());

    assert!(matches!(handle_key_event(&mut state, ctrl('p')), TuiAction::SubmitInput(_)));
    assert_eq!(state.metrics().model, "gpt-5.2-codex");

    // open_model_picker hydrates recent_models at top; Down selects index 1 ("gpt-5.2-codex")
    let mut state2 = ChatAppState::new(SessionMetrics {
        model: "claude-sonnet-4-5".to_owned(),
        ..SessionMetrics::default()
    });
    state2.set_qioqio_home(qhome.clone());
    state2.open_model_picker();
    assert_eq!(state2.active_palette_mode(), Some(PaletteMode::ModelPicker));

    // Left/Right clamps [Low..Max]
    handle_key_event(&mut state2, key(KeyCode::Left));
    assert_eq!(state2.active_reasoning_effort(), ReasoningEffort::Low);
    handle_key_event(&mut state2, key(KeyCode::Left));
    assert_eq!(state2.active_reasoning_effort(), ReasoningEffort::Low);
    handle_key_event(&mut state2, key(KeyCode::Right));
    handle_key_event(&mut state2, key(KeyCode::Right));
    handle_key_event(&mut state2, key(KeyCode::Right));
    assert_eq!(state2.active_reasoning_effort(), ReasoningEffort::Max);
    handle_key_event(&mut state2, key(KeyCode::Right));
    assert_eq!(state2.active_reasoning_effort(), ReasoningEffort::Max);

    // Select index 1 with Down + Enter -> session-only (does NOT overwrite config.toml)
    handle_key_event(&mut state2, key(KeyCode::Down));
    let _ = handle_key_event(&mut state2, key(KeyCode::Enter));
    assert_eq!(state2.metrics().model, "gpt-5.2-codex");
    let cfg_after_enter = fs::read_to_string(qhome.join("config.toml")).unwrap();
    assert!(
        cfg_after_enter.contains(r#"default_model = "claude-sonnet-4-5""#),
        "Enter must be session-only:\n{cfg_after_enter}"
    );

    // Custom model + Ctrl+S persists global default + [roles.worker].model
    state2.open_model_picker_with_models(&["claude-sonnet-4-5", "gpt-5-codex"]);
    for ch in "my-custom-model-v2".chars() {
        handle_key_event(&mut state2, key(KeyCode::Char(ch)));
    }
    let _ = handle_key_event(&mut state2, ctrl('s'));
    assert_eq!(state2.metrics().model, "my-custom-model-v2");
    let cfg_after_save = fs::read_to_string(qhome.join("config.toml")).unwrap();
    assert!(cfg_after_save.contains(r#"default_model = "my-custom-model-v2""#), "{cfg_after_save}");
    assert!(cfg_after_save.contains(r#"reasoning_effort = "max""#), "{cfg_after_save}");
    assert!(cfg_after_save.contains(r#"model = "my-custom-model-v2""#), "{cfg_after_save}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn controller_settings_plugins_prefix_guard_reset_effort_model_and_scopes() {
    let dir = M3TempDir::new("ctrl_prefix");
    let qhome = dir.path().join(".qioqio");
    let ws = dir.path().join("ws");
    fs::create_dir_all(&qhome).unwrap();
    fs::create_dir_all(&ws).unwrap();
    fs::write(qhome.join("config.toml"), "[ui]\nlanguage = \"en-US\"\n").unwrap();

    let usage = json!({
        "input_tokens": 100,
        "output_tokens": 15,
        "cached_tokens": 50,
        "cache_creation_tokens": 0,
        "reasoning_tokens": 0
    });
    let mock_path = write_mock_script(
        &ws,
        "m3_mock.json",
        json!({
            "steps": [
                {"role": "worker", "action": "response", "response": {"model": "mock-model", "content": "Turn 1 ok", "tool_calls": [], "usage": usage, "finish_reason": "stop"}},
                {"role": "worker", "action": "response", "response": {"model": "mock-model", "content": "Turn 2 ok", "tool_calls": [], "usage": usage, "finish_reason": "stop"}},
                {"role": "worker", "action": "response", "response": {"model": "mock-model", "content": "Turn 3 ok", "tool_calls": [], "usage": usage, "finish_reason": "stop"}},
                {"role": "worker", "action": "response", "response": {"model": "mock-model", "content": "Turn 4 ok", "tool_calls": [], "usage": usage, "finish_reason": "stop"}}
            ]
        }),
    );

    let local_overlay =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml");
    let profile = load_local_test_profile(&[local_overlay]);
    let (ctrl, mut ev_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.clone(),
        session_dir: Some(dir.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock_path),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .expect("spawn controller");

    // 1. /settings and /plugins output
    let SlashOutcome::Output(settings_txt) = execute_slash_command(
        parse_slash_command_localized("/settings", Locale::EnUs).unwrap().unwrap(),
        &ctrl,
    )
    .await
    .unwrap() else {
        panic!("expected Output");
    };
    assert!(settings_txt.contains("General") && settings_txt.contains("M01") && settings_txt.contains("M12"));

    let SlashOutcome::Output(plugins_txt) = execute_slash_command(
        parse_slash_command_localized("/plugins", Locale::EnUs).unwrap().unwrap(),
        &ctrl,
    )
    .await
    .unwrap() else {
        panic!("expected Output");
    };
    assert!(plugins_txt.contains("[Substrate]") && plugins_txt.contains("[Capability]") && plugins_txt.contains("[Scaffold]"));

    // 2. Turn 1 establishes PrefixStabilityGuard baseline (epoch == 0)
    ctrl.submit_input("hello turn 1").await.unwrap();
    collect_until_idle(&mut ev_rx, 10).await;
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    // 3. Live settings: /effort max, /model my-custom-model-v2, /settings set max_steps 20 -> epoch stays 0!
    let _ = execute_slash_command(SlashCommand::Effort(Some("max".to_owned())), &ctrl)
        .await
        .unwrap();
    assert!(execute_slash_command(SlashCommand::Effort(Some("ultra_bogus".to_owned())), &ctrl).await.is_err());
    let _ = execute_slash_command(SlashCommand::Model(vec!["my-custom-model-v2".to_owned()]), &ctrl)
        .await
        .unwrap();
    assert!(execute_slash_command(SlashCommand::Model(vec!["\"\"".to_owned()]), &ctrl).await.is_err());
    let _ = execute_slash_command(SlashCommand::Settings("set max_steps 20".to_owned()), &ctrl)
        .await
        .unwrap();
    assert_eq!(ctrl.session().budget_limits().await.max_steps, 20);
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0), "Live settings must not reset prefix");

    // Config.toml untouched by session-only /model
    assert!(!fs::read_to_string(qhome.join("config.toml")).unwrap().contains("my-custom-model-v2"));

    // Turn 2 succeeds and ModelRequest reflects updated model & effort=max
    ctrl.submit_input("hello turn 2").await.unwrap();
    collect_until_idle(&mut ev_rx, 10).await;
    let events = ctrl.event_log().all_events().await.unwrap();
    let last_req = events
        .iter()
        .rev()
        .find_map(|e| match &e.payload {
            EventPayload::ModelRequest { model, reasoning_effort, .. } => Some((model.clone(), *reasoning_effort)),
            _ => None,
        })
        .expect("Turn 2 ModelRequest");
    assert_eq!(last_req.0, "my-custom-model-v2");
    assert_eq!(last_req.1, Some(ReasoningEffort::Max));

    // 4. Reset Prefix settings: toggle m08, disable ast_grep, disable codemode -> epoch increments, Turn 3 & 4 succeed!
    let _ = execute_slash_command(SlashCommand::Plugins(vec!["toggle".to_owned(), "m08".to_owned()]), &ctrl)
        .await
        .unwrap();
    let _ = execute_slash_command(SlashCommand::Settings("set m01.enable_ast_grep false".to_owned()), &ctrl)
        .await
        .unwrap();
    let _ = execute_slash_command(SlashCommand::Settings("set m03.enable_codemode false".to_owned()), &ctrl)
        .await
        .unwrap();
    assert!(ctrl.prefix_guard_epochs().iter().any(|&e| e >= 1), "Reset Prefix must bump guard epoch");

    ctrl.submit_input("hello turn 3").await.unwrap();
    collect_until_idle(&mut ev_rx, 10).await;
    ctrl.submit_input("hello turn 4").await.unwrap();
    collect_until_idle(&mut ev_rx, 10).await;

    let all_ev = ctrl.event_log().all_events().await.unwrap();
    let err_dump = format!("{all_ev:?}");
    assert!(!err_dump.contains("prefix_mutation"), "prefix_mutation must not occur:\n{err_dump}");

    // 5. Validation & M10 warning & Project scope isolation
    assert!(execute_slash_command(SlashCommand::Plugins(vec!["toggle".to_owned(), "m99_unknown".to_owned()]), &ctrl).await.is_err());
    assert!(execute_slash_command(SlashCommand::Settings("set max_steps 0".to_owned()), &ctrl).await.is_err());
    assert!(execute_slash_command(SlashCommand::Settings("set bogus_key true".to_owned()), &ctrl).await.is_err());

    let SlashOutcome::Output(m10_warn) = execute_slash_command(
        SlashCommand::Plugins(vec!["disable".to_owned(), "m10".to_owned()]),
        &ctrl,
    )
    .await
    .unwrap() else {
        panic!("expected warning");
    };
    assert!(m10_warn.contains("m10_safety_guard") || m10_warn.contains("WARNING"));

    let _ = execute_slash_command(SlashCommand::Settings("scope project".to_owned()), &ctrl)
        .await
        .unwrap();
    let _ = execute_slash_command(SlashCommand::Settings("m08_blind_review=true".to_owned()), &ctrl)
        .await
        .unwrap();
    let _ = execute_slash_command(SlashCommand::Settings("set network_mode scoped_whitelist".to_owned()), &ctrl)
        .await
        .unwrap();
    let _ = execute_slash_command(SlashCommand::Settings("set worker_executor acp:pi_agent".to_owned()), &ctrl)
        .await
        .unwrap();
    assert!(ws.join(".qioqio/profile.toml").is_file());
    let user_cfg = fs::read_to_string(qhome.join("config.toml")).unwrap();
    assert!(!user_cfg.contains("pi_agent"), "Project scope must not touch config.toml");

    // /provider switch
    let SlashOutcome::Output(prov_out) = execute_slash_command(
        SlashCommand::ProviderSwitch("ollama".to_owned()),
        &ctrl,
    )
    .await
    .unwrap() else {
        panic!("expected Output");
    };
    assert!(prov_out.contains("ollama"));

    let _ = ctrl.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nl_settings_bilingual_preview_confirm_cancel_guards_and_plain_parity() {
    // 1. Unit parser tests (EN + ZH + rejection guards)
    let d1 = parse_nl_settings_instruction("switch language to chinese and disable m08").unwrap();
    assert_eq!(d1.changes.len(), 2);
    assert_eq!(d1.changes[0].key, "language");
    assert_eq!(d1.changes[0].new_value, "zh-CN");
    assert_eq!(d1.changes[1].key, "m08_clean_critic");
    assert_eq!(d1.changes[1].new_value, "false");

    let d2 = parse_nl_settings_instruction("关闭响铃通知").unwrap();
    assert_eq!(d2.changes[0].key, "bell_on_idle");
    assert_eq!(d2.changes[0].new_value, "false");

    let d3 = parse_nl_settings_instruction("开启HUD").unwrap();
    assert_eq!(d3.changes[0].key, "hud_enabled");
    assert_eq!(d3.changes[0].new_value, "true");

    let d4 = parse_nl_settings_instruction("set max_steps 24").unwrap();
    assert_eq!(d4.changes[0].key, "max_steps");
    assert_eq!(d4.changes[0].new_value, "24");

    assert!(parse_nl_settings_instruction("set max_steps 0").is_err());
    assert!(parse_nl_settings_instruction("max_tokens -5").is_err());
    assert!(parse_nl_settings_instruction("set openai api_key sk-123456").is_err());
    assert!(parse_nl_settings_instruction("xyzzy completely unrelated text").is_err());

    // 2. TUI modal cancel & confirm
    let mut tui_state = ChatAppState::new(SessionMetrics::default());
    tui_state.preview_nl_settings_diff(d1.clone());
    assert!(tui_state.has_pending_nl_diff());
    handle_key_event(&mut tui_state, key(KeyCode::Esc));
    assert!(!tui_state.has_pending_nl_diff());
    assert_eq!(tui_state.locale(), Locale::EnUs);

    tui_state.preview_nl_settings_diff(d1);
    let act = handle_key_event(&mut tui_state, key(KeyCode::Enter));
    assert!(matches!(act, TuiAction::ApplySettingsDiff(_)));
    assert!(!tui_state.has_pending_nl_diff());
    assert_eq!(tui_state.locale(), Locale::ZhCn);

    // 3. --ui plain parity (0 model requests!)
    let dir = M3TempDir::new("nl_plain");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();
    let local_overlay =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml");
    let profile = load_local_test_profile(&[local_overlay]);
    let (ctrl, ev_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: dir.path().to_path_buf(),
        session_dir: Some(dir.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome),
    })
    .await
    .unwrap();

    let (reader, _prompts) = ScriptedM3PlainReader::new(vec![
        "/settings switch language to chinese and disable m08",
        "n",
        "/settings switch language to chinese and disable m08",
        "y",
        "/quit",
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl.clone(), ev_rx, hitl_rx, driver, None, false)
        .await
        .expect("run plain");

    assert_eq!(ctrl.locale(), Locale::ZhCn);
    let events = ctrl.event_log().all_events().await.unwrap();
    assert!(
        !events.iter().any(|e| matches!(e.payload, EventPayload::ModelRequest { .. })),
        "offline NL /settings must emit 0 ModelRequest events"
    );
}

#[test]
fn settings_console_section_tabs_provider_picker_and_user_scope_preserve_toml() {
    let dir = M3TempDir::new("console_tabs");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();
    fs::write(
        qhome.join("config.toml"),
        "[custom_keep]\nfoo = \"bar\"\n",
    )
    .unwrap();
    fs::write(
        qhome.join("credentials.toml"),
        "[providers.openai]\napi_key = \"sk-openai-test-secret-9988\"\nsource = \"manual\"\n",
    )
    .unwrap();

    let mut state = ChatAppState::new(SessionMetrics::default());
    state.set_qioqio_home(qhome.clone());
    state.open_provider_picker();
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::ProviderPicker));

    let mut term = Terminal::new(TestBackend::new(100, 30)).expect("100x30");
    term.draw(|f| tui_render::render(f, &mut state)).expect("draw provider picker");
    let prov_txt = buffer_text(term.backend());
    assert!(prov_txt.contains("openai"), "{prov_txt}");
    assert!(prov_txt.contains("✓ ready"), "{prov_txt}");
    assert!(!prov_txt.contains("sk-openai-test-secret-9988"), "raw key must be masked!");

    handle_key_event(&mut state, key(KeyCode::Esc));
    state.open_settings_console();
    // Tab cycles All -> General -> Plugins -> InfraAndRoles -> All
    handle_key_event(&mut state, key(KeyCode::Tab));
    term.draw(|f| tui_render::render(f, &mut state)).expect("draw General");
    let g_txt = buffer_text(term.backend());
    assert!(g_txt.contains("General"), "{g_txt}");

    handle_key_event(&mut state, key(KeyCode::Tab));
    term.draw(|f| tui_render::render(f, &mut state)).expect("draw Plugins");
    let p_txt = buffer_text(term.backend());
    assert!(p_txt.contains("[Substrate]"), "{p_txt}");

    handle_key_event(&mut state, key(KeyCode::Tab));
    term.draw(|f| tui_render::render(f, &mut state)).expect("draw Infra");
    let i_txt = buffer_text(term.backend());
    assert!(i_txt.contains("Sandbox Backend"), "{i_txt}");

    // User scope persistence preserves unrelated TOML sections
    let diff = parse_nl_settings_instruction("turn off bell notifications").unwrap();
    let user_changes: Vec<_> = diff
        .changes
        .into_iter()
        .map(|mut c| {
            c.scope = crate::interactive::settings::SettingScope::User;
            c
        })
        .collect();
    let mut prof = qioqio_profiles::ProfileConfig::default();
    let mut aux = qioqio_profiles::UserAuxConfig::default();
    let mut loc = Locale::EnUs;
    crate::interactive::settings::apply_changes_to_candidate(&user_changes, &mut prof, &mut aux, &mut loc).unwrap();
    crate::interactive::settings::persist_changes_to_scope(
        &user_changes,
        &prof,
        &aux,
        loc,
        &qhome,
        dir.path(),
        true,
    )
    .unwrap();
    let raw_cfg = fs::read_to_string(qhome.join("config.toml")).unwrap();
    assert!(raw_cfg.contains("[custom_keep]"), "unrelated section clobbered:\n{raw_cfg}");
    assert!(raw_cfg.contains("bell_on_idle = false"), "{raw_cfg}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tui_settings_and_plugins_console_scope_stepping_persists_user_and_project_and_preserves_scope() {
    use crate::interactive::settings::SettingScope;

    let dir = M3TempDir::new("tui_scope_sync");
    let qhome = dir.path().join(".qioqio");
    let ws = dir.path().join("ws");
    fs::create_dir_all(&qhome).unwrap();
    fs::create_dir_all(&ws).unwrap();
    fs::write(qhome.join("config.toml"), "[custom_keep]\nfoo = \"bar\"\n").unwrap();

    let local_overlay =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml");
    let profile = load_local_test_profile(&[local_overlay]);
    let (ctrl, mut ev_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.clone(),
        session_dir: Some(dir.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .expect("spawn controller");

    let mut state = ChatAppState::new(ctrl.metrics_snapshot());
    state.set_locale(ctrl.locale());
    state.set_qioqio_home(qhome.clone());
    while let Ok(ev) = ev_rx.try_recv() {
        state.apply_controller_event(ev);
    }
    assert_eq!(state.active_scope, SettingScope::Session);

    // 1. Open SettingsConsole, step Right -> User, filter to bell_on_idle, Enter -> persists to config.toml
    state.open_settings_console();
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::SettingsConsole));
    assert_eq!(handle_key_event(&mut state, key(KeyCode::Right)), TuiAction::Redraw);
    assert_eq!(state.active_scope, SettingScope::User);
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::SettingsConsole));

    for ch in "bell_on_idle".chars() {
        assert_eq!(handle_key_event(&mut state, key(KeyCode::Char(ch))), TuiAction::Redraw);
    }
    let TuiAction::SubmitInput(user_cmd) = handle_key_event(&mut state, key(KeyCode::Enter)) else {
        panic!("expected SubmitInput for User toggle");
    };
    assert_eq!(user_cmd, "/settings set --scope user bell_on_idle false");
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::SettingsConsole));

    let parsed = parse_slash_command_localized(&user_cmd, state.locale).unwrap().unwrap();
    execute_slash_command(parsed, &ctrl).await.expect("execute user scope toggle");
    while let Ok(ev) = ev_rx.try_recv() {
        state.apply_controller_event(ev);
    }
    assert_eq!(state.active_scope, SettingScope::User, "SettingsSynced must preserve User scope");
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::SettingsConsole));
    let user_cfg = fs::read_to_string(qhome.join("config.toml")).unwrap();
    assert!(user_cfg.contains("[custom_keep]"), "unrelated section clobbered:\n{user_cfg}");
    assert!(user_cfg.contains("bell_on_idle = false"), "User config missing bell_on_idle:\n{user_cfg}");
    assert!(!ws.join(".qioqio/profile.toml").exists(), "User toggle must not write Project profile.toml");

    // 2. Open PluginsConsole, step Right -> Project, filter to m08_clean_critic, Enter -> persists to .qioqio/profile.toml
    assert_eq!(handle_key_event(&mut state, key(KeyCode::Esc)), TuiAction::Redraw);
    state.open_plugins_console();
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::PluginsConsole));
    assert_eq!(handle_key_event(&mut state, key(KeyCode::Right)), TuiAction::Redraw);
    assert_eq!(state.active_scope, SettingScope::Project);
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::PluginsConsole));

    for ch in "m08".chars() {
        assert_eq!(handle_key_event(&mut state, key(KeyCode::Char(ch))), TuiAction::Redraw);
    }
    let TuiAction::SubmitInput(proj_cmd) = handle_key_event(&mut state, key(KeyCode::Enter)) else {
        panic!("expected SubmitInput for Project plugin toggle");
    };
    assert!(
        proj_cmd.starts_with("/settings set --scope project m08"),
        "unexpected Project cmd: {proj_cmd}"
    );
    let parsed_proj = parse_slash_command_localized(&proj_cmd, state.locale).unwrap().unwrap();
    execute_slash_command(parsed_proj, &ctrl).await.expect("execute project scope toggle");
    while let Ok(ev) = ev_rx.try_recv() {
        state.apply_controller_event(ev);
    }
    assert_eq!(state.active_scope, SettingScope::Project, "SettingsSynced must preserve Project scope");
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::PluginsConsole));
    let proj_cfg = fs::read_to_string(ws.join(".qioqio/profile.toml")).expect("Project profile.toml written");
    assert!(proj_cfg.contains("m08_clean_critic"), "m08_clean_critic should be enabled in profile.toml:\n{proj_cfg}");
    let user_cfg_after = fs::read_to_string(qhome.join("config.toml")).unwrap();
    assert!(!user_cfg_after.contains("[plugins]"), "Project toggle must not write [plugins] to config.toml:\n{user_cfg_after}");

    // 3. Step Right -> Session, toggle m08 back off -> updates session without mutating Project profile.toml
    assert_eq!(handle_key_event(&mut state, key(KeyCode::Right)), TuiAction::Redraw);
    assert_eq!(state.active_scope, SettingScope::Session);
    let TuiAction::SubmitInput(sess_cmd) = handle_key_event(&mut state, key(KeyCode::Enter)) else {
        panic!("expected SubmitInput for Session plugin toggle");
    };
    assert_eq!(sess_cmd, "/settings set --scope session m08_clean_critic false");
    let parsed_sess = parse_slash_command_localized(&sess_cmd, state.locale).unwrap().unwrap();
    execute_slash_command(parsed_sess, &ctrl).await.expect("execute session scope toggle");
    while let Ok(ev) = ev_rx.try_recv() {
        state.apply_controller_event(ev);
    }
    assert_eq!(state.active_scope, SettingScope::Session);
    assert!(
        !state.profile_snapshot.plugins.enabled.iter().any(|p| p == "m08_clean_critic"),
        "Session toggle should disable m08_clean_critic in memory"
    );
    let proj_cfg_after_sess = fs::read_to_string(ws.join(".qioqio/profile.toml")).unwrap();
    assert_eq!(proj_cfg_after_sess, proj_cfg, "Session toggle must not mutate Project profile.toml");

    // 4. Invalid --scope on /settings set returns error without mutating active_scope
    let bogus = parse_slash_command_localized("/settings set --scope bogus hud_enabled false", Locale::EnUs).unwrap().unwrap();
    assert!(execute_slash_command(bogus, &ctrl).await.is_err());

    let _ = ctrl.shutdown().await;
}


