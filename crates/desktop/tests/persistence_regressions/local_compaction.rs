use super::*;

#[gpui_kit::test]
fn real_desktop_lost_response_compaction_retry_and_reopen_reconciles_without_duplicates(
    cx: &mut TestAppContext,
) {
    let Some(real_harness) = require_workspace_harness_bin() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace");
    let qioqio_home = tmp.path().join("qioqio_home");
    fs::create_dir_all(workspace.join(".qioqio")).unwrap();
    fs::write(
        workspace.join(".qioqio/profile.toml"),
        "[plugins.config.m05_context_hygiene]\ncompaction_keep_recent = 2\n",
    )
    .unwrap();
    fs::create_dir_all(&qioqio_home).unwrap();

    // Wrapper binary for `compact`: runs real `qioqio-harness compact`, logs every `--request-id`,
    // and drops stdout once whenever `drop_flag` exists (simulating lost stdout / killed worker
    // AFTER runtime already committed the CompactionCheckpoint).
    let wrapper = tmp.path().join("harness-wrapper.sh");
    let drop_flag = tmp.path().join("drop-next-stdout.flag");
    let fail_silent_flag = tmp.path().join("fail-silent-before-commit.flag");
    let calls_log = tmp.path().join("compact-calls.log");
    fs::write(
        &wrapper,
        format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             if [[ \"${{1:-}}\" == \"compact\" ]]; then\n\
               req=\"\"\n\
               args=(\"$@\")\n\
               for ((i=0; i<${{#args[@]}}; i++)); do\n\
                 if [[ \"${{args[$i]}}\" == \"--request-id\" ]]; then\n\
                   req=\"${{args[$((i+1))]}}\"\n\
                 fi\n\
               done\n\
               printf '%s\\n' \"$req\" >> \"{}\"\n\
               if [[ -f \"{}\" ]]; then\n\
                 rm -f \"{}\"\n\
                 exit 1\n\
               fi\n\
               out=\"$(\"{}\" \"$@\")\"\n\
               if [[ -f \"{}\" ]]; then\n\
                 rm -f \"{}\"\n\
                 exit 0\n\
               fi\n\
               printf '%s\\n' \"$out\"\n\
               exit 0\n\
             fi\n\
             exec \"{}\" \"$@\"\n",
            calls_log.display(),
            fail_silent_flag.display(),
            fail_silent_flag.display(),
            real_harness.display(),
            drop_flag.display(),
            drop_flag.display(),
            real_harness.display()
        ),
    )
    .expect("write wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let ui = UiDriver::launch(cx);
    let rt = ui.store_read(cx, |s| s.runtime.clone());
    let (base_url, srv_handle) = spawn_local_openai_server(&rt);

    let db_path = tmp.path().join("desktop.db");
    let cfg_path = tmp.path().join("desktop.toml");
    DesktopConfig {
        auto_start_daemon: false,
        use_in_memory_db: false,
        default_model_id: "gpt-4o-mini".to_owned(),
        ..DesktopConfig::default()
    }
    .save(&cfg_path)
    .unwrap();

    let env_overrides = vec![
        (
            "QIOQIO_HARNESS_BIN".to_owned(),
            wrapper.to_string_lossy().into_owned(),
        ),
        ("QIOQIO_ALLOW_LOCAL_NETWORK".to_owned(), "1".to_owned()),
        (
            "QIOQIO_HOME".to_owned(),
            qioqio_home.to_string_lossy().into_owned(),
        ),
        ("OPENAI_BASE_URL".to_owned(), base_url),
        ("OPENAI_API_KEY".to_owned(), "test-local-key".to_owned()),
    ];
    ui.store_update(cx, |s| {
        *s = DesktopStore::bootstrap(
            s.runtime.clone(),
            cfg_path.clone(),
            db_path.clone(),
            false,
            TracingRingBuffer::new(),
        );
        s.disable_auto_acp_probe = true;
        s.live_turn_env_overrides = env_overrides.clone();
        s.add_project_from_path(&workspace);
    });

    let tid = ui.store_read(cx, |s| s.active_thread_id.clone().unwrap());
    let sess_log = ui.store_read(cx, |s| s.thread_session_dir(&tid).join("events.jsonl"));

    let send_turn = |cx: &mut TestAppContext, prompt: &str, expected_responses: usize| {
        ui.set_composer_text(cx, prompt);
        ui.click(cx, "cmp-send-circle");
        assert!(
            ui.wait_until(cx, Duration::from_secs(15), |s| {
                fs::read_to_string(&sess_log)
                    .unwrap_or_default()
                    .matches("\"type\":\"model_response\"")
                    .count()
                    >= expected_responses
                    && !s.is_local_session_busy(&tid)
                    && !s.active_thread().unwrap().status.is_active_work()
            }),
            "timed out waiting for turn {expected_responses}"
        );
    };

    // Seed 3 real turns (6 active messages > workspace keep_recent=2 -> compactable)
    send_turn(cx, "RETRY_TURN_1 track rollout progress", 1);
    send_turn(
        cx,
        &format!("RETRY_TURN_2 {}", "beta context ".repeat(90)),
        2,
    );
    send_turn(cx, "RETRY_TURN_3 brief status", 3);

    // 1. Arm lost stdout and trigger /compact -> runtime commits checkpoint #1, Desktop sees UnknownOutcome
    fs::write(&drop_flag, b"1").unwrap();
    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(12), |s| {
            s.compaction_in_flight.is_none()
                && s.toasts.iter().any(|t| t.level == ToastLevel::Error)
        }),
        "lost-response compact must surface an error toast and clear in-flight"
    );

    let ckpts_after_lost = fs::read_to_string(&sess_log)
        .unwrap()
        .matches("\"type\":\"compaction_checkpoint\"")
        .count();
    assert_eq!(ckpts_after_lost, 1, "runtime committed checkpoint #1");
    let pending_req_1 = ui.store_read(cx, |s| {
        let db_snap = s.db.load_workspace().unwrap().unwrap();
        let db_th = db_snap.threads.iter().find(|t| t.id == tid).unwrap();
        let db_cards = db_snap.timelines[&tid]
            .iter()
            .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
            .count();
        assert_eq!(
            db_cards, 0,
            "unconfirmed compact must not fabricate card yet"
        );
        db_th.pending_compaction_request_id.clone()
    });
    let req_1 = pending_req_1.expect("pending_compaction_request_id must be retained in SQLite");

    // 2. Retry /compact in Desktop UI -> reconciles checkpoint #1 WITHOUT appending a 2nd checkpoint!
    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(10), |s| {
            s.compaction_in_flight.is_none()
                && s.active_timeline()
                    .iter()
                    .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
                    .count()
                    == 1
        }),
        "retry /compact must reconcile the missing card"
    );
    assert_eq!(
        fs::read_to_string(&sess_log)
            .unwrap()
            .matches("\"type\":\"compaction_checkpoint\"")
            .count(),
        1,
        "retrying /compact after lost response MUST NOT append a duplicate CompactionCheckpoint"
    );
    assert_eq!(
        ui.store_read(cx, |s| s
            .active_thread()
            .unwrap()
            .pending_compaction_request_id
            .clone()),
        None,
        "pending_compaction_request_id must clear once reconciled"
    );

    // 3. Run 3 more turns, lose stdout on compact #2, then verify reopening a fresh DesktopStore reconciles it!
    send_turn(
        cx,
        &format!("RETRY_TURN_4 {}", "gamma context ".repeat(90)),
        4,
    );
    send_turn(
        cx,
        &format!("RETRY_TURN_5 {}", "delta context ".repeat(90)),
        5,
    );
    send_turn(cx, "RETRY_TURN_6 check", 6);
    ui.store_update(cx, |s| s.toasts.clear());
    fs::write(&drop_flag, b"1").unwrap();
    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(12), |s| {
            s.compaction_in_flight.is_none()
                && s.toasts.iter().any(|t| t.level == ToastLevel::Error)
        }),
        "second lost-response compact must surface error"
    );
    let req_2 = ui
        .store_read(cx, |s| {
            s.active_thread()
                .unwrap()
                .pending_compaction_request_id
                .clone()
        })
        .expect("req_2 retained after second lost response");
    assert_ne!(
        req_2, req_1,
        "fresh compaction after confirmed success must generate a new request_id"
    );
    assert_eq!(
        fs::read_to_string(&sess_log)
            .unwrap()
            .matches("\"type\":\"compaction_checkpoint\"")
            .count(),
        2
    );

    // Reopen fresh DesktopStore from SQLite -> reconciles card #2 & clears pending_compaction_request_id
    let reopened = DesktopStore::bootstrap(
        rt.clone(),
        cfg_path.clone(),
        db_path.clone(),
        false,
        TracingRingBuffer::new(),
    );
    let reopened_th = reopened.threads.iter().find(|t| t.id == tid).unwrap();
    assert_eq!(
        reopened_th.pending_compaction_request_id, None,
        "reopen must reconcile committed pending compaction and clear request_id"
    );
    let reopened_cards = reopened.timelines[&tid]
        .iter()
        .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
        .count();
    assert_eq!(reopened_cards, 2, "reopen must backfill checkpoint card #2");
    assert_eq!(
        reopened.timelines[&tid]
            .iter()
            .filter(|i| matches!(i, TimelineItem::UserMessage { .. }))
            .count(),
        6,
        "all 6 original UserMessages must be preserved verbatim"
    );

    // 4. Subsequent /compact after 3 more turns: first attempt fails silently BEFORE commit
    //    (UnknownOutcome, 0 new checkpoints), then retry MUST reuse the exact same `--request-id`
    //    and commit checkpoint #3 once!
    ui.store_update(cx, |s| {
        *s = reopened;
        s.disable_auto_acp_probe = true;
        s.live_turn_env_overrides = env_overrides.clone();
    });
    send_turn(
        cx,
        &format!("RETRY_TURN_7 {}", "epsilon context ".repeat(90)),
        7,
    );
    send_turn(
        cx,
        &format!("RETRY_TURN_8 {}", "zeta context ".repeat(90)),
        8,
    );
    send_turn(cx, "RETRY_TURN_9 final", 9);

    ui.store_update(cx, |s| s.toasts.clear());
    fs::write(&fail_silent_flag, b"1").unwrap();
    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(12), |s| {
            s.compaction_in_flight.is_none()
                && s.toasts.iter().any(|t| t.level == ToastLevel::Error)
        }),
        "silent pre-commit failure must surface error and retain request_id"
    );
    let req_3_pending = ui
        .store_read(cx, |s| {
            s.active_thread()
                .unwrap()
                .pending_compaction_request_id
                .clone()
        })
        .expect("req_3 must be retained after silent pre-commit failure");
    assert_ne!(req_3_pending, req_1);
    assert_ne!(req_3_pending, req_2);

    ui.set_composer_text(cx, "/compact 100");
    ui.click(cx, "cmp-send-circle");
    assert!(
        ui.wait_until(cx, Duration::from_secs(12), |s| {
            s.compaction_in_flight.is_none()
                && s.active_timeline()
                    .iter()
                    .filter(|i| matches!(i, TimelineItem::ContextCompaction { .. }))
                    .count()
                    == 3
        }),
        "retry after pre-commit silent failure must commit card #3"
    );
    assert_eq!(
        fs::read_to_string(&sess_log)
            .unwrap()
            .matches("\"type\":\"compaction_checkpoint\"")
            .count(),
        3
    );
    let logged_reqs: Vec<String> = fs::read_to_string(&calls_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        logged_reqs.len(),
        4,
        "expected 4 subprocess invocations (req_1, req_2, req_3 failed, req_3 retried), got {logged_reqs:?}"
    );
    assert_eq!(logged_reqs[0], req_1);
    assert_eq!(logged_reqs[1], req_2);
    assert_eq!(logged_reqs[2], req_3_pending);
    assert_eq!(
        logged_reqs[3], req_3_pending,
        "retry must forward the EXACT same pending request_id"
    );
    eprintln!(
        "[persistence_regressions] PASS real_desktop_lost_response_compaction_retry_and_reopen: checkpoints=3, logged_reqs={logged_reqs:?}"
    );

    srv_handle.abort();
}
