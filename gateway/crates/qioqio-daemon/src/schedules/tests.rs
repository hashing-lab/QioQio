use super::*;
use qioqio_contract::{
    ClientLeaseRequest, CreateScheduleRequest, MISSED_RUN_GRACE_MS, ReportScheduleRunRequest,
    STALE_RUNNING_TIMEOUT_MS, ScheduleRunStatus, ScheduleTrigger, ScheduleWorkMode,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

fn sample_create_req(id: Option<&str>, trigger: ScheduleTrigger) -> CreateScheduleRequest {
    CreateScheduleRequest {
        id: id.map(str::to_owned),
        project_id: "proj-1".into(),
        project_root: None,
        thread_id: Some("thr-1".into()),
        session_dir: None,
        session_mode: None,
        title: "Run tests".into(),
        prompt: "Run cargo test".into(),
        trigger,
        work_mode: ScheduleWorkMode::Act,
        enabled: true,
        tz_offset_secs: 0,
        max_runs: None,
        model: None,
        provider: None,
        profile: None,
        executor: None,
        max_retries: 0,
        retry_backoff_secs: None,
        webhook_url: None,
    }
}

#[test]
fn schedule_save_failure_rolls_back_claim_and_crud() {
    let dir = std::env::temp_dir().join(format!("qioqio-storage-{}", Uuid::new_v4()));
    let path = dir.join("schedules.json");
    std::fs::create_dir_all(&dir).unwrap();
    let store = ScheduleStore::load_or_init(Some(path.clone()));
    let task = store
        .create(
            sample_create_req(None, ScheduleTrigger::Interval { every_secs: 120 }),
            1_800_000_000_000,
        )
        .unwrap();
    std::fs::rename(&path, dir.join("saved.json")).unwrap();
    std::fs::create_dir(&path).unwrap(); // A local fixture: atomic file replacement must fail.
    assert!(
        store
            .create(
                sample_create_req(None, ScheduleTrigger::Interval { every_secs: 120 }),
                task.created_at_ms
            )
            .is_err()
    );
    assert!(store.delete(&task.id).is_err());
    assert!(
        store
            .claim_manual_run(&task.id, task.created_at_ms, "fixture")
            .is_err()
    );
    assert!(
        store
            .claim_due_for_daemon(task.created_at_ms + 130_000)
            .is_empty()
    );
    let (unchanged, runs) = store.get(&task.id).unwrap();
    assert_eq!(unchanged.run_count, 0);
    assert_eq!(unchanged.last_status, ScheduleRunStatus::Idle);
    assert!(runs.is_empty());
    assert_eq!(store.snapshot(None, None).schedules.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn late_schedule_receipt_cannot_complete_a_new_run() {
    let store = ScheduleStore::in_memory();
    let base = 1_800_000_000_000;
    let task = store
        .create(
            sample_create_req(None, ScheduleTrigger::Interval { every_secs: 120 }),
            base,
        )
        .unwrap();
    let (_, first) = store
        .claim_manual_run(&task.id, base + 1, "fixture")
        .unwrap();
    let report = |id: &str| ReportScheduleRunRequest {
        status: ScheduleRunStatus::Succeeded,
        run_id: Some(id.to_owned()),
        executor: None,
        summary: None,
        error: None,
        finished_at_ms: None,
    };
    store
        .report_run(&task.id, report(&first.id), base + 2)
        .unwrap();
    let (_, next) = store
        .claim_manual_run(&task.id, base + 3, "fixture")
        .unwrap();
    assert!(
        store
            .report_run(&task.id, report(&first.id), base + 4)
            .is_err()
    );
    let (active, _) = store.get(&task.id).unwrap();
    assert_eq!(active.active_run_id.as_deref(), Some(next.id.as_str()));
    assert_eq!(active.last_status, ScheduleRunStatus::Running);
    assert!(
        store
            .report_run(&task.id, report(&next.id), base + 5)
            .is_ok()
    );
}

#[test]
fn unreadable_schedule_store_preserves_existing_data() {
    let dir = std::env::temp_dir().join(format!("qioqio-schedule-corrupt-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("schedules.json");
    std::fs::write(&path, "not JSON").unwrap();
    let store = ScheduleStore::load_or_init(Some(path.clone()));
    let req = sample_create_req(None, ScheduleTrigger::Interval { every_secs: 120 });
    assert!(store.create(req, 1_800_000_000_000).is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "not JSON");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn schedule_store_crud_lease_claim_and_persistence() {
    let dir = std::env::temp_dir().join(format!("qioqio_sched_store_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = schedules_file_under(&dir);
    let now = 1_800_000_000_000i64;

    let store = ScheduleStore::load_or_init(Some(path.clone()));
    let mut req = sample_create_req(None, ScheduleTrigger::Interval { every_secs: 120 });
    req.max_runs = Some(2);
    let created = store.create(req, now).expect("create schedule");
    assert_eq!(created.next_run_at_ms, Some(now + 120_000));

    // Reload from disk verifies 0600 atomic persistence
    let reloaded = ScheduleStore::load_or_init(Some(path.clone()));
    assert_eq!(reloaded.snapshot(None, None).schedules.len(), 1);

    // Active desktop client lease covers thr-1 -> daemon skips, desktop claims
    let due_t = now + 125_000;
    let lease_resp = reloaded.heartbeat_and_claim_for_client(
        ClientLeaseRequest {
            client_id: "desktop-1".into(),
            thread_ids: vec!["thr-1".into()],
            project_ids: vec!["proj-1".into()],
            active_run_ids: Vec::new(),
            ttl_ms: 20_000,
        },
        due_t,
    );
    assert_eq!(lease_resp.claimed.len(), 1);
    assert_eq!(lease_resp.claimed[0].run_count, 1);
    assert!(reloaded.claim_due_for_daemon(due_t).is_empty());

    // Report success
    let done = reloaded
        .report_run(
            &created.id,
            ReportScheduleRunRequest {
                status: ScheduleRunStatus::Succeeded,
                run_id: lease_resp.claimed[0].active_run_id.clone(),
                executor: Some("desktop".into()),
                summary: Some("All tests passed".into()),
                error: None,
                finished_at_ms: Some(due_t + 5_000),
            },
            due_t + 5_000,
        )
        .expect("report run");
    assert_eq!(done.last_status, ScheduleRunStatus::Succeeded);

    // Once lease expires and next trigger is due, daemon claims it (hits max_runs=2 -> disabled)
    let due_t2 = due_t + 130_000;
    let daemon_claimed = reloaded.claim_due_for_daemon(due_t2);
    assert_eq!(daemon_claimed.len(), 1);
    assert_eq!(daemon_claimed[0].0.run_count, 2);
    assert!(!daemon_claimed[0].0.enabled);

    assert!(reloaded.delete(&created.id).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn startup_and_runtime_recover_deadlocked_running_tasks() {
    let dir = std::env::temp_dir().join(format!("qioqio_sched_recover_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = schedules_file_under(&dir);
    let now = 1_800_000_000_000i64;

    let store = ScheduleStore::load_or_init(Some(path.clone()));
    let created = store
        .create(
            sample_create_req(
                Some("sched-stuck"),
                ScheduleTrigger::Interval { every_secs: 60 },
            ),
            now,
        )
        .unwrap();
    // Claim task -> Running, then simulate daemon crash (reload without reporting)
    let _ = store
        .claim_manual_run(&created.id, now + 1000, "qioqiod")
        .unwrap();
    // Overlapping manual run while Running must be rejected
    assert!(
        store
            .claim_manual_run(&created.id, now + 2000, "qioqiod")
            .is_err()
    );

    let reloaded = ScheduleStore::load_or_init(Some(path.clone()));
    let (task, runs) = reloaded.get(&created.id).unwrap();
    assert_eq!(task.last_status, ScheduleRunStatus::Failed);
    assert!(task.last_error.as_deref().unwrap_or("").contains("restart"));
    assert!(runs.iter().all(|r| r.finished_at_ms.is_some()));
    assert_eq!(runs[0].trigger_origin, Some(qioqio_contract::ScheduleRunOrigin::Manual));
    assert!(!task.enabled);
    assert!(task.next_run_at_ms.is_none());

    // Runtime stale Running recovery (> STALE_RUNNING_TIMEOUT_MS)
    let t_run = now + 10_000;
    let _ = reloaded
        .claim_manual_run(&created.id, t_run, "desktop")
        .unwrap();
    let t_stale = t_run + STALE_RUNNING_TIMEOUT_MS + 10_000;
    assert_eq!(reloaded.recover_stale_running(t_stale), 1);
    let (after_stale, _) = reloaded.get(&created.id).unwrap();
    assert_eq!(after_stale.last_status, ScheduleRunStatus::Failed);
    assert!(
        after_stale
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("outcome unknown after timeout")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn runtime_sleep_wake_calibration_prevents_thundering_herd() {
    let now = 1_800_000_000_000i64;
    let store = ScheduleStore::in_memory();
    let created = store
        .create(
            sample_create_req(
                Some("sched-wake"),
                ScheduleTrigger::Interval { every_secs: 3600 },
            ),
            now,
        )
        .unwrap();
    // Laptop sleeps 3h while daemon keeps running -> claim_due_for_daemon must mark Missed, NOT fire!
    let wake = now + 3 * 3_600_000;
    let claimed = store.claim_due_for_daemon(wake);
    assert!(
        claimed.is_empty(),
        "overdue task beyond 5m grace window must not fire after sleep/wake"
    );
    let (task, runs) = store.get(&created.id).unwrap();
    assert_eq!(task.last_status, ScheduleRunStatus::Missed);
    assert!(task.next_run_at_ms.unwrap() > wake);
    assert!(runs.iter().any(|r| r.status == ScheduleRunStatus::Missed));

    // Within 5m grace window, it SHOULD fire normally
    let next = task.next_run_at_ms.unwrap();
    let within_grace = next + MISSED_RUN_GRACE_MS - 10_000;
    let claimed_ok = store.claim_due_for_daemon(within_grace);
    assert_eq!(claimed_ok.len(), 1);
    assert_eq!(claimed_ok[0].1.trigger_origin, Some(qioqio_contract::ScheduleRunOrigin::Timer));
}

#[test]
fn failure_auto_retry_backoff_and_past_once_rejection() {
    let now = 1_800_000_000_000i64;
    let store = ScheduleStore::in_memory();

    // Past Once schedule must be rejected when enabled
    let past_req = sample_create_req(
        None,
        ScheduleTrigger::Once {
            run_at_ms: now - 1000,
        },
    );
    assert!(store.create(past_req, now).is_err());

    // Create Once schedule with max_retries = 2 and 60s base backoff
    let mut req = sample_create_req(
        Some("sched-retry"),
        ScheduleTrigger::Once {
            run_at_ms: now + 60_000,
        },
    );
    req.max_retries = 2;
    req.retry_backoff_secs = Some(60);
    let created = store.create(req, now).unwrap();

    // Claim and report failure #1 -> re-enabled with 60s backoff
    let t1 = now + 65_000;
    let claimed1 = store.claim_due_for_daemon(t1);
    assert_eq!(claimed1.len(), 1);
    let after_fail1 = store
        .report_run(
            &created.id,
            ReportScheduleRunRequest {
                status: ScheduleRunStatus::Failed,
                run_id: Some(claimed1[0].1.id.clone()),
                executor: Some("qioqiod".into()),
                summary: None,
                error: Some("transient error".into()),
                finished_at_ms: Some(t1 + 1000),
            },
            t1 + 1000,
        )
        .unwrap();
    assert!(after_fail1.enabled);
    assert_eq!(after_fail1.retry_count, 1);
    assert_eq!(after_fail1.next_run_at_ms, Some(t1 + 1000 + 60_000));

    // Claim retry #1 and report failure #2 -> re-enabled with 120s backoff
    let t2 = t1 + 65_000;
    let claimed2 = store.claim_due_for_daemon(t2);
    assert_eq!(claimed2.len(), 1);
    let after_fail2 = store
        .report_run(
            &created.id,
            ReportScheduleRunRequest {
                status: ScheduleRunStatus::Failed,
                run_id: Some(claimed2[0].1.id.clone()),
                executor: Some("qioqiod".into()),
                summary: None,
                error: Some("transient error 2".into()),
                finished_at_ms: Some(t2 + 1000),
            },
            t2 + 1000,
        )
        .unwrap();
    assert!(after_fail2.enabled);
    assert_eq!(after_fail2.retry_count, 2);
    assert_eq!(after_fail2.next_run_at_ms, Some(t2 + 1000 + 120_000));

    // Claim retry #2 and succeed -> retry_count reset, Once stays disabled
    let t3 = t2 + 125_000;
    let claimed3 = store.claim_due_for_daemon(t3);
    assert_eq!(claimed3.len(), 1);
    let after_ok = store
        .report_run(
            &created.id,
            ReportScheduleRunRequest {
                status: ScheduleRunStatus::Succeeded,
                run_id: Some(claimed3[0].1.id.clone()),
                executor: Some("qioqiod".into()),
                summary: Some("Recovered".into()),
                error: None,
                finished_at_ms: Some(t3 + 1000),
            },
            t3 + 1000,
        )
        .unwrap();
    assert!(!after_ok.enabled);
    assert_eq!(after_ok.retry_count, 0);
}

#[test]
fn external_manual_run_routes_to_active_desktop_lease_or_falls_back_to_daemon() {
    let now = 1_800_000_000_000i64;
    let store = ScheduleStore::in_memory();
    let created = store
        .create(
            sample_create_req(
                Some("sched-manual"),
                ScheduleTrigger::Interval { every_secs: 3600 },
            ),
            now,
        )
        .unwrap();

    // Register active desktop lease
    let _ = store.heartbeat_and_claim_for_client(
        ClientLeaseRequest {
            client_id: "desktop-live".into(),
            thread_ids: vec!["thr-1".into()],
            project_ids: vec!["proj-1".into()],
            active_run_ids: Vec::new(),
            ttl_ms: 20_000,
        },
        now,
    );

    // External caller queues manual run -> daemon skips while lease is live, desktop claims on next heartbeat
    let queued = store.enqueue_manual_run(&created.id, now + 1000).unwrap();
    assert_eq!(queued.last_status, ScheduleRunStatus::Queued);
    assert!(store.claim_due_for_daemon(now + 2000).is_empty());

    let hb = store.heartbeat_and_claim_for_client(
        ClientLeaseRequest {
            client_id: "desktop-live".into(),
            thread_ids: vec!["thr-1".into()],
            project_ids: vec!["proj-1".into()],
            active_run_ids: Vec::new(),
            ttl_ms: 20_000,
        },
        now + 3000,
    );
    assert_eq!(hb.claimed.len(), 1);
    assert_eq!(hb.claimed[0].id, created.id);
    assert_eq!(hb.claimed[0].last_status, ScheduleRunStatus::Running);

    // Complete run, enqueue again, let lease expire -> daemon picks it up!
    let _ = store
        .report_run(
            &created.id,
            ReportScheduleRunRequest {
                status: ScheduleRunStatus::Succeeded,
                run_id: hb.claimed[0].active_run_id.clone(),
                executor: Some("desktop".into()),
                summary: Some("ok".into()),
                error: None,
                finished_at_ms: Some(now + 4000),
            },
            now + 4000,
        )
        .unwrap();
    let _ = store.enqueue_manual_run(&created.id, now + 5000).unwrap();
    let after_lease_expiry = now + 30_000;
    let daemon_claimed = store.claim_due_for_daemon(after_lease_expiry);
    assert_eq!(daemon_claimed.len(), 1);
    assert_eq!(daemon_claimed[0].0.id, created.id);
}

#[tokio::test]
async fn webhook_delivery_posts_completion_payload() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let n = sock.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await;
        req
    });

    let store = ScheduleStore::in_memory();
    let mut req = sample_create_req(
        Some("sched-hook"),
        ScheduleTrigger::Interval { every_secs: 60 },
    );
    req.webhook_url = Some(format!("http://{addr}/hook"));
    let task = store.create(req, 1_800_000_000_000).unwrap();

    dispatch_schedule_webhook(&task, "qioqiod", Some("All green"), None);
    let received = tokio::time::timeout(std::time::Duration::from_secs(3), server)
        .await
        .expect("webhook timed out")
        .expect("server join");
    assert!(received.starts_with("POST /hook HTTP/1.1"));
    assert!(received.contains("schedule.completed"));
    assert!(received.contains("sched-hook"));
    assert!(received.contains("All green"));
}

#[test]
fn session_mode_reuse_mints_dedicated_thread_and_new_clears_binding() {
    use qioqio_contract::{ScheduleSessionMode, UpdateScheduleRequest};

    let store = ScheduleStore::in_memory();
    let now = 1_800_000_000_000i64;

    let mut req = sample_create_req(
        Some("sched-dedicated"),
        ScheduleTrigger::Interval { every_secs: 120 },
    );
    req.thread_id = None;
    req.session_mode = Some(ScheduleSessionMode::ReuseThread);
    let created = store.create(req, now).unwrap();
    assert_eq!(created.effective_session_mode(), ScheduleSessionMode::ReuseThread);
    let minted_tid = created.thread_id.clone().expect("auto-minted dedicated thread id");
    assert!(minted_tid.starts_with("th-sched-"));

    // Switching to NewThreadEachRun clears thread_id & session_dir.
    let switched = store
        .update(
            &created.id,
            UpdateScheduleRequest {
                session_mode: Some(ScheduleSessionMode::NewThreadEachRun),
                ..UpdateScheduleRequest::default()
            },
            now + 1000,
        )
        .unwrap();
    assert_eq!(switched.effective_session_mode(), ScheduleSessionMode::NewThreadEachRun);
    assert!(switched.thread_id.is_none());
    assert!(switched.session_dir.is_none());

    // Explicitly clearing thread_id while keeping ReuseThread (e.g. thread deleted) does NOT re-mint.
    let re_bound = store
        .update(
            &created.id,
            UpdateScheduleRequest {
                session_mode: Some(ScheduleSessionMode::ReuseThread),
                thread_id: Some(Some("thr-existing".into())),
                ..UpdateScheduleRequest::default()
            },
            now + 2000,
        )
        .unwrap();
    assert_eq!(re_bound.thread_id.as_deref(), Some("thr-existing"));
    let cleared = store
        .update(
            &created.id,
            UpdateScheduleRequest {
                enabled: Some(false),
                thread_id: Some(None),
                session_dir: Some(None),
                ..UpdateScheduleRequest::default()
            },
            now + 3000,
        )
        .unwrap();
    assert!(!cleared.enabled);
    assert!(cleared.thread_id.is_none());
}

#[test]
fn headless_jsonl_context_estimator_respects_latest_compaction_checkpoint() {
    let dir = std::env::temp_dir().join(format!("qioqio-sched-est-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let log = dir.join("events.jsonl");
    let big_reply = "x".repeat(4000);
    let content = format!(
        "{}\n{}\n{}\n{}\n",
        serde_json::json!({
            "id": "e1",
            "payload": { "type": "user_input", "content": "first turn" }
        }),
        serde_json::json!({
            "id": "e2",
            "payload": {
                "type": "model_response",
                "content": big_reply,
                "usage": { "input_tokens": 50000, "output_tokens": 2000 }
            }
        }),
        serde_json::json!({
            "id": "e3",
            "payload": { "type": "compaction_checkpoint", "summary": "compact summary", "kept_messages": [] }
        }),
        serde_json::json!({
            "id": "e4",
            "payload": { "type": "user_input", "content": "next turn" }
        }),
    );
    std::fs::write(&log, content).unwrap();
    let est = super::runner::estimate_active_context_tokens_from_jsonl(&log).expect("estimate");
    // Must reflect only post-compaction payload (~<100 tokens), NOT the pre-compaction 1000+ tokens.
    assert!(est < 100, "expected post-compaction estimate < 100, got {est}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn client_lease_rejects_archived_reuse_thread_and_refreshes_active_run_heartbeat() {
    use qioqio_contract::{ClientLeaseRequest, ScheduleSessionMode};

    let store = ScheduleStore::in_memory();
    let now = 1_800_000_000_000i64;

    // 1. ReuseThread bound to "thr-archived" must NOT be claimed when client only advertises "thr-live" + same project_id.
    let mut archived_req = sample_create_req(
        Some("sched-archived-thr"),
        ScheduleTrigger::Interval { every_secs: 60 },
    );
    archived_req.project_id = "proj-shared".into();
    archived_req.thread_id = Some("thr-archived".into());
    archived_req.session_mode = Some(ScheduleSessionMode::ReuseThread);
    store.create(archived_req, now).unwrap();

    // 2. ReuseThread bound to "thr-live" IS claimed and gets a run_id.
    let mut live_req = sample_create_req(
        Some("sched-live-thr"),
        ScheduleTrigger::Interval { every_secs: 60 },
    );
    live_req.project_id = "proj-shared".into();
    live_req.thread_id = Some("thr-live".into());
    live_req.session_mode = Some(ScheduleSessionMode::ReuseThread);
    store.create(live_req, now).unwrap();

    let lease_resp = store.heartbeat_and_claim_for_client(
        ClientLeaseRequest {
            client_id: "desk-1".into(),
            thread_ids: vec!["thr-live".into()],
            project_ids: vec!["proj-shared".into()],
            ttl_ms: 15_000,
            active_run_ids: Vec::new(),
        },
        now + 61_000,
    );
    assert_eq!(lease_resp.claimed.len(), 1);
    assert_eq!(lease_resp.claimed[0].id, "sched-live-thr");
    let run_id = lease_resp.claimed[0]
        .active_run_id
        .clone()
        .expect("active run id");

    // 3. Refreshing active_run_ids past the 15-min stale timeout keeps the run alive instead of timing it out.
    let hb_time = now + 61_000 + 10 * 60_000;
    store.heartbeat_and_claim_for_client(
        ClientLeaseRequest {
            client_id: "desk-1".into(),
            thread_ids: vec!["thr-live".into()],
            project_ids: vec!["proj-shared".into()],
            ttl_ms: 15_000,
            active_run_ids: vec![run_id.clone()],
        },
        hb_time,
    );
    let after_16m = now + 61_000 + 16 * 60_000;
    let check = store.heartbeat_and_claim_for_client(
        ClientLeaseRequest {
            client_id: "desk-1".into(),
            thread_ids: vec!["thr-live".into()],
            project_ids: vec!["proj-shared".into()],
            ttl_ms: 15_000,
            active_run_ids: vec![run_id.clone()],
        },
        after_16m,
    );
    let live_task = check
        .schedules
        .iter()
        .find(|t| t.id == "sched-live-thr")
        .unwrap();
    assert_eq!(live_task.active_run_id.as_deref(), Some(run_id.as_str()));
    assert_eq!(live_task.last_status, ScheduleRunStatus::Running);
}

#[test]
fn claim_due_for_daemon_respects_permits_and_retry_never_burns_max_runs_or_reenables_paused() {
    use qioqio_contract::{ReportScheduleRunRequest, UpdateScheduleRequest};

    let store = ScheduleStore::in_memory();
    let now = 1_800_000_000_000i64;

    // Create 6 due schedules; daemon semaphore has MAX_CONCURRENT_RUNS (4) permits,
    // so claim_due_for_daemon must claim at most 4 at once.
    for i in 0..6 {
        let mut req = sample_create_req(
            Some(&format!("sched-cap-{i}")),
            ScheduleTrigger::Interval { every_secs: 60 },
        );
        req.max_runs = Some(2);
        req.max_retries = 2;
        store.create(req, now).unwrap();
    }
    let claimed = store.claim_due_for_daemon(now + 61_000);
    assert_eq!(
        claimed.len(),
        store.run_semaphore().available_permits(),
        "must bound claims to available semaphore permits"
    );

    // Failed run with max_retries=2 & max_runs=2 schedules retry WITHOUT burning max_runs.
    let (first, _) = &claimed[0];
    let run_id = first.active_run_id.clone().unwrap();
    let after_fail = store
        .report_run(
            &first.id,
            ReportScheduleRunRequest {
                status: ScheduleRunStatus::Failed,
                run_id: Some(run_id),
                executor: Some("qioqiod".into()),
                summary: None,
                error: Some("transient error".into()),
                finished_at_ms: Some(now + 65_000),
            },
            now + 65_000,
        )
        .unwrap();
    assert!(after_fail.enabled, "retry should remain enabled");
    assert_eq!(after_fail.retry_count, 1);
    assert_eq!(
        after_fail.run_count, 0,
        "scheduled retry must decrement run_count so retries do not burn max_runs"
    );

    // Manually pausing a schedule while a run is in-flight must NOT be re-enabled by auto-retry on failure.
    let (second, _) = &claimed[1];
    let second_run = second.active_run_id.clone().unwrap();
    store
        .update(
            &second.id,
            UpdateScheduleRequest {
                enabled: Some(false),
                ..UpdateScheduleRequest::default()
            },
            now + 62_000,
        )
        .unwrap();
    let after_paused_fail = store
        .report_run(
            &second.id,
            ReportScheduleRunRequest {
                status: ScheduleRunStatus::Failed,
                run_id: Some(second_run),
                executor: Some("qioqiod".into()),
                summary: None,
                error: Some("failed after pause".into()),
                finished_at_ms: Some(now + 66_000),
            },
            now + 66_000,
        )
        .unwrap();
    assert!(
        !after_paused_fail.enabled,
        "auto-retry must NEVER re-enable a manually paused schedule"
    );
}

#[test]
fn schedule_id_validation_ssrf_guard_and_secret_redaction() {
    use qioqio_contract::{is_forbidden_webhook_ip, validate_schedule_id, validate_webhook_url};
    use std::net::IpAddr;

    assert!(validate_schedule_id("sched-ok_123").is_ok());
    assert!(validate_schedule_id("../evil").is_err());
    assert!(validate_schedule_id("sched id\r\n").is_err());

    assert!(is_forbidden_webhook_ip("169.254.169.254".parse::<IpAddr>().unwrap()));
    assert!(is_forbidden_webhook_ip("100.100.100.200".parse::<IpAddr>().unwrap()));
    assert!(is_forbidden_webhook_ip("10.0.0.5".parse::<IpAddr>().unwrap()));
    assert!(is_forbidden_webhook_ip("fc00::1".parse::<IpAddr>().unwrap()));
    assert!(!is_forbidden_webhook_ip("127.0.0.1".parse::<IpAddr>().unwrap()));
    assert!(validate_webhook_url("http://169.254.169.254/latest/meta-data/").is_err());
    assert!(validate_webhook_url("https://hooks.example.com/notify").is_ok());

    let leaked = "Authorization: Bearer sk-1234567890abcdef1234567890abcdef";
    let redacted = super::runner::redact_schedule_text(leaked, None);
    assert!(!redacted.contains("sk-1234567890abcdef1234567890abcdef"));
}
