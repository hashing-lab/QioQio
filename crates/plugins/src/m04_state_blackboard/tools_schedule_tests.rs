use super::*;

#[test]
fn schedule_file_fallback_crud_and_validation() {
    let dir = std::env::temp_dir().join(format!("qioqio_sched_tool_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let now_ms = 1_800_000_000_000i64;

    let created = with_locked_schedules_file(&dir, |doc| {
        let trig = parse_trigger_args(
            &json!({ "trigger_kind": "interval", "interval": "15m" }),
            now_ms,
            0,
        )?;
        let next = compute_next_run_ms(&trig, now_ms, 0);
        let task = ScheduledTask {
            id: "sched-1".into(),
            project_id: "proj-x".into(),
            project_root: None,
            thread_id: Some("thr-x".into()),
            session_dir: None,
            session_mode: None,
            title: "Check CI".into(),
            prompt: "Check CI status".into(),
            trigger: trig,
            work_mode: ScheduleWorkMode::Act,
            enabled: true,
            tz_offset_secs: 0,
            next_run_at_ms: next,
            last_run_at_ms: None,
            active_run_id: None,
            last_status: ScheduleRunStatus::Idle,
            last_error: None,
            run_count: 0,
            max_runs: None,
            model: None,
            provider: None,
            profile: None,
            executor: None,
            max_retries: 0,
            retry_count: 0,
            retry_backoff_secs: None,
            webhook_url: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        doc.schedules.push(task.clone());
        Ok((json!(task), true))
    })
    .expect("create in file");
    assert_eq!(created["id"], json!("sched-1"));

    let listed = with_locked_schedules_file(&dir, |doc| Ok((json!(doc.schedules.len()), false)))
        .expect("list");
    assert_eq!(listed, json!(1));

    assert!(
        parse_trigger_args(&json!({ "trigger_kind": "interval", "every_secs": 10 }), now_ms, 0)
            .is_err()
    );
    assert_eq!(
        safe_work_mode_from_args(&json!({ "work_mode": "auto" })),
        ScheduleWorkMode::Act
    );
    let _ = std::fs::remove_dir_all(&dir);
}
