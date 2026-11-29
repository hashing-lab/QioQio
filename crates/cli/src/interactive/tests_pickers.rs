use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_profiles::{CliOverrides, load_effective_profile_with_user};
use serde_json::json;

use crate::auth::StoredProviderEntry;
use crate::auth::scanner::ScannerEnv;
use crate::auth::store::{load_credentials, upsert_provider_entry};
use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController, SessionMetrics,
};
use crate::interactive::hud::SwarmLaneStatus;
use crate::interactive::interception::{
    InterceptionBanner, InterceptionChoice, handle_interception_key_event,
};
use crate::interactive::onboarding::{OnboardingSession, SetupStep, TuiSetupEvent};
use crate::interactive::palette::{PaletteAction, PaletteMode};
use crate::interactive::tui::TuiAction;
use crate::interactive::tui_palette::{execute_composer_submission, handle_palette_key};
use crate::interactive::tui_state::ChatAppState;
use crate::wiring::resolve_profiles_dir;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_pickers_{prefix}_{}_{n}",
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

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn bare_slash_commands_open_keyboard_pickers_with_live_filter() {
    let dir = TempDirGuard::new("bare_slash_pickers");
    let qhome = dir.path().join(".qioqio");
    upsert_provider_entry(
        &qhome,
        "openai",
        StoredProviderEntry {
            api_key: Some("sk-openai-dummy-1234".to_owned()),
            source: Some("manual".to_owned()),
            ..StoredProviderEntry::default()
        },
    )
    .unwrap();

    let commands = [
        ("/lang", "zh", "/lang zh"),
        ("/team", "audit", "/team audit-wolfpack"),
        ("/mode", "plan", "/mode plan"),
        ("/hud", "off", "/hud off"),
        ("/plan", "status", "/plan status"),
        ("/focus", "auditor", "/focus auditor-1"),
        ("/kill", "auditor", "/kill auditor-1"),
        ("/login", "ollama", "/login ollama"),
        ("/logout", "openai", "/logout openai"),
    ];

    for (cmd, filter_text, expected_submit) in commands {
        let mut state = ChatAppState::new(SessionMetrics::default());
        state.locale = Locale::EnUs;
        state.qioqio_home = qhome.clone();
        state.hud.lanes.push(SwarmLaneStatus {
            role_label: "auditor-1".to_owned(),
            status: "working".to_owned(),
        });
        let act = execute_composer_submission(&mut state, cmd.to_owned());
        assert!(
            matches!(act, TuiAction::Redraw),
            "bare {cmd} should open picker cleanly"
        );
        let pal = state.palette.as_ref().expect("picker must be open");
        assert_eq!(pal.mode, PaletteMode::OptionPicker);

        for ch in filter_text.chars() {
            handle_palette_key(&mut state, key(KeyCode::Char(ch)));
        }
        handle_palette_key(&mut state, key(KeyCode::Down));
        handle_palette_key(&mut state, key(KeyCode::Up));
        let enter_act = handle_palette_key(&mut state, key(KeyCode::Enter));
        match enter_act {
            TuiAction::SubmitInput(line) => {
                assert_eq!(line, expected_submit, "picker {cmd} resolved command");
            }
            other => panic!("expected SubmitInput for {cmd}, got {:?}", other),
        }
    }

    // Bare /model opens ModelPicker with discovered built-in + cached models and filters cleanly
    let mut state = ChatAppState::new(SessionMetrics::default());
    let _ = execute_composer_submission(&mut state, "/model".to_owned());
    let pal = state.palette.as_ref().expect("model picker must open");
    assert_eq!(pal.mode, PaletteMode::ModelPicker);
    assert!(pal.filtered_items().iter().any(|it| matches!(&it.action, PaletteAction::SelectModel { .. })));

    for ch in "deepseek-reasoner".chars() {
        handle_palette_key(&mut state, key(KeyCode::Char(ch)));
    }
    let enter_act = handle_palette_key(&mut state, key(KeyCode::Enter));
    match enter_act {
        TuiAction::SubmitInput(line) => {
            assert!(
                line.starts_with("/model ") && line.contains("deepseek-reasoner"),
                "unexpected /model submit line: {line}"
            );
        }
        other => panic!("expected SubmitInput for /model, got {:?}", other),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn model_switch_with_import_agent_auto_imports_pi_api_key_and_updates_profile() {
    let dir = TempDirGuard::new("model_pi_import");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();

    let pi_dir = dir.path().join("pi_home");
    fs::create_dir_all(pi_dir.join(".pi/agent")).unwrap();
    fs::write(
        pi_dir.join(".pi/agent/models.json"),
        r#"{
          "providers": {
            "openrouter": {
              "baseUrl": "https://or-pi.example.invalid/api/v1",
              "api": "openai-completions",
              "apiKey": "sk-or-autoimport-pi-4242",
              "models": [{"id": "qwen/qwen3-coder-plus"}]
            }
          }
        }"#,
    )
    .unwrap();
    let pi_env = ScannerEnv::with_home(&pi_dir);
    let added = crate::interactive::controller_settings::auto_import_agent_credential(
        &qhome,
        "openrouter",
        "qwen/qwen3-coder-plus",
        true,
        &pi_env,
    );
    assert_eq!(added, vec!["sk-or-autoimport-pi-4242".to_owned()]);
    let saved_creds = load_credentials(&qhome).unwrap();
    let or_entry = saved_creds
        .providers
        .get("openrouter")
        .expect("openrouter credential imported");
    assert_eq!(or_entry.api_key.as_deref(), Some("sk-or-autoimport-pi-4242"));
    assert_eq!(
        or_entry.base_url.as_deref(),
        Some("https://or-pi.example.invalid/api/v1")
    );
    assert_eq!(or_entry.adapter_kind.as_deref(), Some("openai"));
    assert_eq!(or_entry.model.as_deref(), Some("qwen/qwen3-coder-plus"));

    let mock_path = dir.write(
        "mock.json",
        &serde_json::to_string_pretty(&json!({ "roles": { "worker": [{ "type": "text", "content": "ok" }] } }))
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
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .unwrap();

    ctrl.submit_input("/model deepseek-reasoner --provider deepseek")
        .await
        .unwrap();

    let mut noticed = String::new();
    while let Ok(Some(ev)) =
        tokio::time::timeout(std::time::Duration::from_secs(2), ev_rx.recv()).await
    {
        if let ControllerEvent::SystemNotice(msg) = ev
            && msg.contains("deepseek-reasoner")
        {
            noticed = msg;
            break;
        }
    }
    assert!(noticed.contains("deepseek-reasoner"), "noticed={noticed}");
    let _ = ctrl.shutdown().await;
}

#[test]
fn onboarding_tui_keyboard_nav_imports_pi_and_filters_models_without_typing_full_name() {
    let dir = TempDirGuard::new("onboard_tui_nav");
    let qhome = dir.path().join(".qioqio");
    dir.write(
        ".pi/agent/models.json",
        r#"{
          "providers": {
            "openrouter": {
              "baseUrl": "https://openrouter.ai/api/v1",
              "api": "openai-completions",
              "apiKey": "sk-or-wizard-key-7788",
              "models": [{"id": "pi-custom-coder-xl"}, {"id": "other-model"}]
            }
          }
        }"#,
    );
    let env = ScannerEnv::with_home(dir.path());
    let mut sess = OnboardingSession::new(Locale::EnUs, qhome.clone(), &env);
    assert_eq!(sess.step, SetupStep::Step1Language);

    // Step 1: Enter selects English
    sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(sess.step, SetupStep::Step2Credentials);

    // Step 2: Touch navigation (Down then Up) so Enter opens Step2PickAction, then pick Import (index 0)
    sess.handle_tui_key(key(KeyCode::Down)).unwrap();
    sess.handle_tui_key(key(KeyCode::Up)).unwrap();
    sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    assert!(matches!(sess.step, SetupStep::Step2PickAction(_)));

    sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(sess.step, SetupStep::Step3Model);

    // Step 3: Live filter "coder-xl" + Down/Up + Enter selects Pi-discovered model without manual full typing
    for ch in "coder-xl".chars() {
        sess.handle_tui_key(key(KeyCode::Char(ch))).unwrap();
    }
    let filtered = sess.filtered_options();
    assert_eq!(filtered[0].token, "pi-custom-coder-xl");
    sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(sess.step, SetupStep::Step4Scenario);

    // Step 4: Enter finishes wizard
    let ev = sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    let res = match ev {
        TuiSetupEvent::Completed(res) => res,
        _ => panic!("expected Completed after Step 4 Enter"),
    };
    assert_eq!(res.chosen_provider.as_deref(), Some("openrouter"));
    assert_eq!(res.chosen_model.as_deref(), Some("pi-custom-coder-xl"));

    let creds = load_credentials(&qhome).unwrap();
    let entry = creds.providers.get("openrouter").expect("imported openrouter");
    assert_eq!(entry.api_key.as_deref(), Some("sk-or-wizard-key-7788"));
    assert_eq!(entry.model.as_deref(), Some("pi-custom-coder-xl"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(qhome.join("credentials.toml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn interception_banner_supports_arrow_navigation_and_enter_confirmation() {
    let mut state = ChatAppState::new(SessionMetrics::default());
    state.pending_interception = Some(InterceptionBanner::from_net_event(
        "api.example.com:443",
        "not in allowlist",
    ));

    let act_r = handle_interception_key_event(&mut state, key(KeyCode::Right));
    assert!(matches!(act_r, Some(TuiAction::Redraw)));
    assert_eq!(state.pending_interception.as_ref().unwrap().selected_idx, 1);

    let act_l = handle_interception_key_event(&mut state, key(KeyCode::Left));
    assert!(matches!(act_l, Some(TuiAction::Redraw)));
    assert_eq!(state.pending_interception.as_ref().unwrap().selected_idx, 0);

    let act_enter = handle_interception_key_event(&mut state, key(KeyCode::Enter));
    match act_enter {
        Some(TuiAction::ResolveInterception { banner, choice }) => {
            assert_eq!(banner.host, "api.example.com");
            assert_eq!(choice, InterceptionChoice::AllowOnce);
        }
        other => panic!("expected ResolveInterception(AllowOnce), got {:?}", other),
    }
}

#[test]
fn model_picker_groups_by_provider_aligns_status_columns_and_dims_unavailable() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::style::Color;
    use crate::auth::model_discovery::{DiscoveredModel, ModelSource};
    use crate::interactive::palette::PaletteState;
    use crate::interactive::palette_render::render_palette;
    use crate::interactive::slash_pickers::build_rich_model_picker_items;

    let candidates = vec![
        DiscoveredModel {
            model_id: "glm-5.3".to_owned(),
            provider: "anthropic".to_owned(),
            source: ModelSource::Active,
            base_url: None,
            adapter_kind: None,
            has_credential: true,
            source_label: "active".to_owned(),
        },
        DiscoveredModel {
            model_id: "glm-5.3-flashx-legal".to_owned(),
            provider: "anthropic".to_owned(),
            source: ModelSource::LiveEndpoint,
            base_url: None,
            adapter_kind: None,
            has_credential: true,
            source_label: "live /models".to_owned(),
        },
        DiscoveredModel {
            model_id: "grok-3".to_owned(),
            provider: "xai".to_owned(),
            source: ModelSource::BuiltinCatalog,
            base_url: None,
            adapter_kind: None,
            has_credential: false,
            source_label: "built-in".to_owned(),
        },
        DiscoveredModel {
            model_id: "z-ai/glm-5.3-flash:batch".to_owned(),
            provider: "openrouter".to_owned(),
            source: ModelSource::LiveEndpoint,
            base_url: None,
            adapter_kind: None,
            has_credential: true,
            source_label: "live /models".to_owned(),
        },
        DiscoveredModel {
            model_id: "gemini-2.5-pro".to_owned(),
            provider: "gemini".to_owned(),
            source: ModelSource::BuiltinCatalog,
            base_url: None,
            adapter_kind: None,
            has_credential: false,
            source_label: "built-in".to_owned(),
        },
    ];

    let items = build_rich_model_picker_items(&candidates, "glm-5.3", "anthropic", false);
    let mut state = ChatAppState::new(SessionMetrics::default());
    state.locale = Locale::EnUs;
    state.palette = Some(PaletteState::with_items(PaletteMode::ModelPicker, items));

    let backend = TestBackend::new(110, 24);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|frame| {
        let pal = state.palette.as_ref().unwrap();
        let area = Rect::new(0, 0, 110, 20);
        let bottom = Rect::new(0, 20, 110, 4);
        render_palette(frame, area, bottom, &state, pal);
    })
    .unwrap();

    let buf = term.backend().buffer();
    let mut row_texts: Vec<String> = Vec::new();
    for y in 0..buf.area.height {
        let mut s = String::new();
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        row_texts.push(s);
    }

    // Channel group headers appear in order: active [anthropic] -> ready [openrouter] -> unavailable [xai], [gemini]
    let pos_anth = row_texts
        .iter()
        .position(|r| r.contains("[anthropic]"))
        .expect("[anthropic] header rendered");
    let pos_or = row_texts
        .iter()
        .position(|r| r.contains("[openrouter]"))
        .expect("[openrouter] header rendered");
    let pos_xai = row_texts
        .iter()
        .position(|r| r.contains("[xai]") && r.contains("(no key)"))
        .expect("[xai] (no key) header rendered");
    let pos_gem = row_texts
        .iter()
        .position(|r| r.contains("[gemini]") && r.contains("(no key)"))
        .expect("[gemini] (no key) header rendered");
    assert!(pos_anth < pos_or && pos_or < pos_xai && pos_xai < pos_gem);

    // Every model row must vertically align status `[` and KV badge `Live` at the exact same column
    let model_markers = [
        "glm-5.3 ",
        "glm-5.3-flashx-legal",
        "z-ai/glm-5.3-flash:batch",
        "grok-3",
        "gemini-2.5-pro",
    ];
    let mut bracket_cols = Vec::new();
    let mut live_cols = Vec::new();
    for marker in model_markers {
        let y = row_texts
            .iter()
            .position(|r| r.contains(marker))
            .unwrap_or_else(|| panic!("row missing {marker}: {row_texts:?}"));
        let line_chars: Vec<char> = (0..buf.area.width)
            .map(|x| buf[(x, y as u16)].symbol().chars().next().unwrap_or(' '))
            .collect();
        let line_str: String = line_chars.iter().collect();
        let b_col = line_chars.iter().position(|&c| c == '[').expect("status [");
        let live_x = (0..buf.area.width)
            .find(|&x| {
                (x as usize + 4 <= line_chars.len())
                    && line_chars[x as usize..x as usize + 4] == ['L', 'i', 'v', 'e']
            })
            .unwrap_or_else(|| panic!("missing Live in row: {line_str}"));
        bracket_cols.push((marker, b_col));
        live_cols.push((marker, live_x));

        // Verify dimmed styling on unavailable grok-3 vs green badge on available glm-5.3
        if marker == "grok-3" {
            let label_x = line_str.find("grok-3").unwrap() as u16;
            assert_eq!(buf[(label_x, y as u16)].fg, Color::DarkGray);
            assert_eq!(buf[(b_col as u16 + 1, y as u16)].fg, Color::Red);
        } else if marker == "glm-5.3 " {
            assert_eq!(buf[(b_col as u16 + 1, y as u16)].fg, Color::Green);
        }
    }
    assert!(
        bracket_cols.windows(2).all(|w| w[0].1 == w[1].1),
        "status columns must align vertically: {bracket_cols:?}"
    );
    assert!(
        live_cols.windows(2).all(|w| w[0].1 == w[1].1),
        "KV/Live columns must align vertically: {live_cols:?}"
    );

    // Filter with "glm" keeps [anthropic] and [openrouter] grouped without [xai]/[gemini]
    if let Some(p) = state.palette.as_mut() {
        p.set_query("glm".to_owned());
    }
    term.draw(|frame| {
        let pal = state.palette.as_ref().unwrap();
        let area = Rect::new(0, 0, 110, 20);
        let bottom = Rect::new(0, 20, 110, 4);
        render_palette(frame, area, bottom, &state, pal);
    })
    .unwrap();
    let buf2 = term.backend().buffer();
    let rendered2: String = (0..buf2.area.height)
        .map(|y| {
            (0..buf2.area.width)
                .map(|x| buf2[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered2.contains("[anthropic]"));
    assert!(rendered2.contains("[openrouter]"));
    assert!(!rendered2.contains("[xai]"));
}
