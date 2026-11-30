use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tui_palette_history_search_live_filter_enter_resume_and_esc_cancel() {
    let ws = TempDirGuard::new("r2_tui_history");
    let qhome = ws.path().join("qhome");
    let alpha_dir = qhome.join("sessions").join("hist alpha spaced");
    seed_session_events(&alpha_dir, vec![
        EventPayload::UserInput { content: "Alpha FTS5 sqlite investigation".to_owned(), metadata: BTreeMap::new() },
        EventPayload::ModelResponse { model: "mock-model".to_owned(), content: "Found alpha root cause".to_owned(), tool_calls: Vec::new(), usage: TokenUsage::default(), finish_reason: FinishReason::Stop },
    ]).await;
    let beta_dir = ws.path().join(".qioqio").join("sessions").join("hist_beta");
    seed_session_events(&beta_dir, vec![
        EventPayload::UserInput { content: "Beta 中文检索会话".to_owned(), metadata: BTreeMap::new() },
    ]).await;

    let mut state = ChatAppState::new(SessionMetrics::default());
    state.set_qioqio_home(qhome.clone());
    state.set_workdir(ws.path().to_path_buf());

    assert_eq!(execute_composer_submission(&mut state, "/history".to_owned()), TuiAction::Redraw);
    assert_eq!(state.active_palette_mode(), Some(PaletteMode::HistorySearch));
    assert_eq!(state.palette.as_ref().expect("pal").filtered_items().len(), 2);

    for ch in "Alpha".chars() {
        handle_key_event(&mut state, KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let filtered_alpha = state.palette.as_ref().expect("pal").filtered_items();
    assert_eq!(filtered_alpha.len(), 1);
    assert_eq!(filtered_alpha[0].id, "history:hist alpha spaced");

    assert_eq!(handle_key_event(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), TuiAction::Redraw);
    assert!(state.palette.is_none());

    execute_composer_submission(&mut state, "/history Alpha".to_owned());
    let TuiAction::SubmitInput(resume_cmd) = handle_key_event(&mut state, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) else {
        panic!("expected SubmitInput(/resume ...)");
    };
    let parsed = parse_slash_command_localized(&resume_cmd, Locale::EnUs).expect("parse").expect("some");
    assert!(matches!(parsed, SlashCommand::Resume(Some(_))));

    let (ctrl, _rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile: load_local_test_profile(&[]),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join(".qioqio/sessions/current_tui")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome),
    })
    .await
    .expect("spawn ctrl");

    let SlashOutcome::HistorySynced { entries, metrics, .. } =
        execute_slash_command(parsed, &ctrl).await.expect("resume via history hit")
    else {
        panic!("expected HistorySynced");
    };
    assert_eq!(metrics.step_count, 1);
    assert!(entries.iter().any(|e| e.content.contains("Alpha FTS5")));
    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_slash_history_picker_cancel_and_session_switch() {
    let ws = TempDirGuard::new("r2_plain_history");
    let qhome = ws.path().join("qhome");
    let target_dir = qhome.join("sessions").join("hist_plain_target");
    seed_session_events(&target_dir, vec![
        EventPayload::UserInput { content: "Plain FTS5 target prompt".to_owned(), metadata: BTreeMap::new() },
        EventPayload::ModelResponse { model: "mock-model".to_owned(), content: "Plain target response".to_owned(), tool_calls: Vec::new(), usage: TokenUsage::default(), finish_reason: FinishReason::Stop },
    ]).await;

    let (ctrl, event_rx, hitl_rx) = InteractiveSessionController::spawn(ControllerConfig {
        profile: load_local_test_profile(&[]),
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("cur_sess")),
        resume: None,
        initial_prompt: None,
        mock_script: None,
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome),
    })
    .await
    .expect("spawn ctrl");

    let (reader, prompts, _) = ScriptedPlainReader::new(vec![
        Ok("/history Plain".to_owned()),
        Ok("cancel".to_owned()),
        Ok("/history Plain".to_owned()),
        Ok("1".to_owned()),
        Ok("/quit".to_owned()),
    ]);
    let driver = PlainInputDriver::from_reader(Box::new(reader));
    run_plain_with_driver(ctrl.clone(), event_rx, hitl_rx, driver, None, false)
        .await
        .expect("run_plain_with_driver");

    let metrics = ctrl.metrics_snapshot();
    assert_eq!(metrics.step_count, 1);
    assert!(metrics.head_event_id.is_some());
    assert!(prompts
        .lock()
        .expect("lock prompts")
        .iter()
        .any(|p| p.contains("Select session # or ID")));
}
