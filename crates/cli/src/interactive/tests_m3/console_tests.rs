use super::*;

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


