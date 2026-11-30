use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_mode_with_m07_verifier_completes_zero_write_and_approve_is_idempotent() {
    let ws = TempDirGuard::new("m4_plan_approve");
    let mut profile = load_local_test_profile(&[]);
    // Require approved.txt to exist on M07 stop verification:
    // - Turn 1 (Plan Mode) has zero writes, proving skip_stop_verify=true completes cleanly.
    // - Turn 2 (after /approve) writes approved.txt and passes M07 stop verification.
    profile
        .plugins
        .config
        .m07_deterministic_verifier
        .stop_verify_commands = vec!["test -f approved.txt".to_owned()];

    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            { "call_id": "p_blk", "name": "write", "arguments": { "path": "blocked.txt", "content": "nope" } }
                        ],
                        "usage": { "input_tokens": 50, "output_tokens": 10, "cached_tokens": 0 }
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Plan:\n1. Create approved.txt\n2. Verify output",
                        "tool_calls": [],
                        "usage": { "input_tokens": 60, "output_tokens": 20, "cached_tokens": 40 }
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "",
                        "tool_calls": [
                            { "call_id": "w_ok", "name": "write", "arguments": { "path": "approved.txt", "content": "unlocked\n" } }
                        ],
                        "usage": { "input_tokens": 70, "output_tokens": 15, "cached_tokens": 50 }
                    }
                },
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "Implemented approved.txt",
                        "tool_calls": [],
                        "usage": { "input_tokens": 80, "output_tokens": 10, "cached_tokens": 60 }
                    }
                }
            ]
        }),
    );

    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn");

    // /approve when no plan exists is safe & idempotent
    let SlashOutcome::Output(empty_app) =
        execute_slash_command(SlashCommand::Approve, &ctrl)
            .await
            .expect("empty approve")
    else {
        panic!("expected Output");
    };
    assert!(empty_app.contains("/approve"));

    // Inline /plan prompt enters Plan Mode and dispatches the read-only turn
    ctrl.submit_input("/plan design auth module")
        .await
        .expect("submit inline /plan");
    let events = collect_until_idle(&mut event_rx, 10).await;
    assert!(ctrl.is_plan_mode());
    assert!(!ws.path().join("blocked.txt").exists(), "write must be blocked in Plan Mode");
    assert!(
        !events.iter().any(|e| matches!(e, ControllerEvent::ErrorNotice(_))),
        "unexpected error during Plan Mode turn: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, ControllerEvent::SystemNotice(s) if s.contains("without verification"))),
        "Plan Mode turn must complete with verified=true despite zero writes: {events:?}"
    );

    let plan_entry = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("read")
        .expect("core:plan written");
    assert_eq!(plan_entry.value["approved"], json!(false));

    // /approve unlocks writes and is idempotent on repeated call
    let SlashOutcome::Output(app1) = execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("approve 1")
    else {
        panic!("expected Output");
    };
    assert!(app1.contains("/approve"));
    assert!(!ctrl.is_plan_mode());

    let SlashOutcome::Output(app2) = execute_slash_command(SlashCommand::Approve, &ctrl)
        .await
        .expect("approve 2")
    else {
        panic!("expected Output");
    };
    assert!(app2.contains("already approved"));

    let approved_entry = ctrl
        .blackboard()
        .read(CORE_PLAN_BLACKBOARD_KEY)
        .await
        .expect("read")
        .expect("core:plan");
    assert_eq!(approved_entry.value["approved"], json!(true));
    assert_eq!(approved_entry.value["status"], json!("approved"));

    // Now write tool succeeds (disable M07 failing command via settings or verify write occurred before stop)
    ctrl.submit_input("execute approved plan")
        .await
        .expect("submit write turn");
    let _ = collect_until_idle(&mut event_rx, 10).await;
    assert_eq!(
        std::fs::read_to_string(ws.path().join("approved.txt")).expect("approved.txt"),
        "unlocked\n"
    );
    assert!(ctrl.prefix_guard_epochs().iter().all(|&e| e == 0));

    ctrl.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_scoped_lease_manager_delegates_and_revokes_on_completion_and_cancellation() {
    let ws = TempDirGuard::new("m4_leases");
    let profile = load_local_test_profile(&[]);
    let mock = write_mock_script(
        ws.path(),
        "mock.json",
        json!({
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "done with lease",
                        "tool_calls": [],
                        "usage": { "input_tokens": 20, "output_tokens": 10, "cached_tokens": 0 }
                    }
                },
                {
                    "role": "worker",
                    "action": "error",
                    "error": { "kind": "transient_rate_limit", "code": 429, "message": "slow down" }
                }
            ]
        }),
    );

    let (ctrl, mut event_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: ws.path().to_path_buf(),
        session_dir: Some(ws.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(ws.path().join("qhome")),
    })
    .await
    .expect("spawn");

    assert!(ctrl.lease_manager().tools().is_empty());
    let err = ctrl
        .lease_manager()
        .attach_lease("bad", 0, Arc::new(BadToolRegisteringPlugin::new()))
        .await
        .expect_err("lease with tools must be rejected");
    assert!(err.to_string().contains("must not register tools"));

    let hits = Arc::new(Mutex::new(Vec::new()));
    let before_count = Arc::new(AtomicUsize::new(0));
    let lease_plugin = Arc::new(RecordingHookLeasePlugin::new(
        Arc::clone(&hits),
        Arc::clone(&before_count),
    ));
    let lease_id = ctrl
        .lease_manager()
        .attach_lease("turn1-tail", 0, lease_plugin)
        .await
        .expect("attach lease");
    assert_eq!(ctrl.active_turn_leases().await, vec![lease_id]);

    ctrl.submit_input("run leased turn").await.expect("submit");
    let _ = collect_until_idle(&mut event_rx, 10).await;

    assert!(
        ctrl.active_turn_leases().await.is_empty(),
        "lease must auto-revoke on turn completion"
    );
    let recorded = hits.lock().expect("lock").clone();
    assert!(recorded.contains(&"before_agent"));
    assert!(recorded.contains(&"before_model"));
    assert!(recorded.contains(&"wrap_model_call"));
    assert!(recorded.contains(&"after_model"));
    assert!(recorded.contains(&"on_stop"));
    assert!(recorded.contains(&"after_agent"));

    // Attach a second lease and cancel the turn -> must also auto-revoke!
    let hits2 = Arc::new(Mutex::new(Vec::new()));
    let before2 = Arc::new(AtomicUsize::new(0));
    ctrl.lease_manager()
        .attach_lease("cancel-tail", 1, Arc::new(RecordingHookLeasePlugin::new(hits2, before2)))
        .await
        .expect("attach lease 2");
    assert_eq!(ctrl.active_turn_leases().await.len(), 1);
    ctrl.submit_input("turn to cancel").await.expect("submit 2");
    ctrl.cancel_turn().await.expect("cancel");
    let _ = collect_until_idle(&mut event_rx, 10).await;
    assert!(
        ctrl.active_turn_leases().await.is_empty(),
        "lease must auto-revoke on turn cancellation"
    );

    ctrl.shutdown().await.expect("shutdown");
}
