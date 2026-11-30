use super::*;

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
