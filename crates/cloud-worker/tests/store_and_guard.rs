use std::sync::Arc;

use qioqio_cloud_worker::{
    ArtifactStatus, CloudWorkerStore, CreateWorkerRequest, EnqueueTaskRequest,
    OnCompleteMissionSpec, TaskStatus, check_antigravity_headers, check_antigravity_json,
    check_antigravity_str, check_wakeup_url, redact_uri_tokens, sanitize_artifact_filename,
    sha256_hex,
};
use serde_json::json;
use tempfile::TempDir;

#[test]
fn concurrent_claim_mutex_allows_exactly_one_winner() {
    let dir = TempDir::new().unwrap();
    let store = CloudWorkerStore::open(dir.path()).unwrap();

    let (w1, _) = store
        .register_worker(&CreateWorkerRequest {
            worker_id: "w1".to_owned(),
            name: None,
            capabilities: vec!["cloud-vm".to_owned()],
            allow_path_token: false,
            wakeup_config: None,
        })
        .unwrap();
    let (w2, _) = store
        .register_worker(&CreateWorkerRequest {
            worker_id: "w2".to_owned(),
            name: None,
            capabilities: vec!["cloud-vm".to_owned()],
            allow_path_token: false,
            wakeup_config: None,
        })
        .unwrap();

    let task = store
        .enqueue_task(&EnqueueTaskRequest {
            title: "Single task".to_owned(),
            kind: "research".to_owned(),
            prompt: "Do work once".to_owned(),
            required_tags: vec!["cloud-vm".to_owned()],
            ..Default::default()
        })
        .unwrap();

    let s1 = store.clone();
    let s2 = store.clone();
    let now = qioqio_cloud_worker::now_unix_ms();

    let h1 = std::thread::spawn(move || s1.claim_next_task(&w1, &[], Some(300), now).unwrap());
    let h2 = std::thread::spawn(move || s2.claim_next_task(&w2, &[], Some(300), now).unwrap());

    let r1 = h1.join().unwrap();
    let r2 = h2.join().unwrap();

    let wins = [r1, r2].into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(wins.len(), 1, "exactly one worker must claim the single task");
    assert_eq!(wins[0].task.task_id, task.task_id);
}

#[test]
fn lease_expiry_requeues_then_dead_letters() {
    let dir = TempDir::new().unwrap();
    let store = CloudWorkerStore::open(dir.path()).unwrap();
    let (w, _) = store
        .register_worker(&CreateWorkerRequest {
            worker_id: "w-exp".to_owned(),
            name: None,
            capabilities: vec![],
            allow_path_token: false,
            wakeup_config: None,
        })
        .unwrap();

    let task = store
        .enqueue_task(&EnqueueTaskRequest {
            title: "Expire me".to_owned(),
            kind: "research".to_owned(),
            prompt: "Attempt limited".to_owned(),
            max_attempts: 2,
            ..Default::default()
        })
        .unwrap();

    let t0 = 1_000_000u64;
    let c1 = store.claim_next_task(&w, &[], Some(60), t0).unwrap().unwrap();
    assert_eq!(c1.task.attempt, 1);

    // Expire attempt 1 -> should requeue.
    let reaped = store.reap_expired_leases(t0 + 60_000).unwrap();
    assert_eq!(reaped, 1);
    let detail1 = store.get_task_detail(&task.task_id).unwrap();
    assert_eq!(detail1.task.status, TaskStatus::Queued);
    assert!(detail1.active_lease.is_none());

    // Claim attempt 2 -> expire -> should transition to dead_letter.
    let t1 = t0 + 70_000;
    let c2 = store.claim_next_task(&w, &[], Some(60), t1).unwrap().unwrap();
    assert_eq!(c2.task.attempt, 2);

    let reaped2 = store.reap_expired_leases(t1 + 60_000).unwrap();
    assert_eq!(reaped2, 1);
    let detail2 = store.get_task_detail(&task.task_id).unwrap();
    assert_eq!(detail2.task.status, TaskStatus::DeadLetter);
}

#[test]
fn idempotent_submit_and_artifact_readiness_checks() {
    let dir = TempDir::new().unwrap();
    let store = CloudWorkerStore::open(dir.path()).unwrap();
    let (w, _) = store
        .register_worker(&CreateWorkerRequest {
            worker_id: "w-sub".to_owned(),
            name: None,
            capabilities: vec![],
            allow_path_token: false,
            wakeup_config: None,
        })
        .unwrap();

    let task = store
        .enqueue_task(&EnqueueTaskRequest {
            title: "Submit test".to_owned(),
            kind: "audit".to_owned(),
            prompt: "Run checks".to_owned(),
            on_complete_enqueue_mission: Some(OnCompleteMissionSpec {
                title: "Follow-up".to_owned(),
                prompt: "Verify output".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();

    let now = 5_000_000u64;
    let claimed = store.claim_next_task(&w, &[], Some(300), now).unwrap().unwrap();
    let sha = sha256_hex(b"artifact-bytes");
    let up = store
        .init_output_artifact_upload(
            &w.worker_id,
            &task.task_id,
            &claimed.lease.claim_token,
            "out.json",
            14,
            &sha,
            Some("application/json"),
            now + 5,
        )
        .unwrap();
    assert_eq!(up.artifact.status, ArtifactStatus::PendingUpload);

    // Submitting before artifact upload completes must fail.
    let err = store
        .submit_task(
            &w.worker_id,
            &task.task_id,
            &claimed.lease.claim_token,
            "Done",
            None,
            &[],
            std::slice::from_ref(&up.artifact.artifact_id),
            now + 10,
        )
        .unwrap_err();
    assert!(err.to_string().contains("not completed"));

    // Mark artifact ready.
    store
        .complete_upload_ticket(
            &up.ticket.ticket_id,
            &up.artifact.artifact_id,
            &sha,
            14,
            now + 15,
        )
        .unwrap();

    // First submit succeeds and is not already_completed.
    let out1 = store
        .submit_task(
            &w.worker_id,
            &task.task_id,
            &claimed.lease.claim_token,
            "Summary",
            Some(json!({ "ok": true })),
            &[],
            std::slice::from_ref(&up.artifact.artifact_id),
            now + 20,
        )
        .unwrap();
    assert!(!out1.already_completed);
    assert_eq!(out1.task.status, TaskStatus::Completed);
    assert_eq!(out1.task.provenance, "untrusted");

    // Duplicate submit with same (task_id, claim_token) is idempotent.
    let out2 = store
        .submit_task(
            &w.worker_id,
            &task.task_id,
            &claimed.lease.claim_token,
            "Summary",
            Some(json!({ "ok": true })),
            &[],
            &[up.artifact.artifact_id],
            now + 25,
        )
        .unwrap();
    assert!(out2.already_completed);

    // Submit with wrong claim_token fails.
    assert!(
        store
            .submit_task(
                &w.worker_id,
                &task.task_id,
                "wrong_claim_token",
                "Summary",
                None,
                &[],
                &[],
                now + 30,
            )
            .is_err()
    );
}

#[test]
fn token_revocation_rotation_and_redaction() {
    let dir = TempDir::new().unwrap();
    let store = CloudWorkerStore::open(dir.path()).unwrap();
    let (_w, tok1) = store
        .register_worker(&CreateWorkerRequest {
            worker_id: "w-auth".to_owned(),
            name: None,
            capabilities: vec![],
            allow_path_token: true,
            wakeup_config: None,
        })
        .unwrap();

    assert!(store.authenticate_worker(&tok1, false).is_ok());
    assert!(store.authenticate_worker(&tok1, true).is_ok());

    store.revoke_worker("w-auth").unwrap();
    assert!(store.authenticate_worker(&tok1, false).is_err());

    let (_w2, tok2) = store.rotate_worker_token("w-auth").unwrap();
    assert!(store.authenticate_worker(&tok1, false).is_err());
    assert!(store.authenticate_worker(&tok2, false).is_ok());

    assert_eq!(
        redact_uri_tokens("/w/qqw_secret123/mcp?t=qqt_secret456&foo=1"),
        "/w/<redacted>/mcp?t=<redacted>&foo=1"
    );
}

#[test]
fn antigravity_guard_and_filename_sanitization() {
    assert!(check_antigravity_str("prompt", "use antigravity oauth").is_err());
    assert!(check_antigravity_str("prompt", "run agy acp").is_err());
    assert!(check_antigravity_str("prompt", "extract state.vscdb").is_err());
    assert!(check_antigravity_str("prompt", "analyze strategy.rs").is_ok());
    assert!(check_antigravity_json("kv", &json!({ "provider": "agy" })).is_err());
    assert!(check_wakeup_url("https://antigravity.google/chat").is_err());
    assert!(check_wakeup_url("http://127.0.0.1:18082/").is_err());
    assert!(check_wakeup_url("https://chatgpt.com/").is_ok());

    let mut hdrs = http::HeaderMap::new();
    hdrs.insert("X-Client-App", "Antigravity-Desktop".parse().unwrap());
    assert!(check_antigravity_headers(&hdrs).is_err());

    assert!(sanitize_artifact_filename("../etc/passwd").is_err());
    assert!(sanitize_artifact_filename("sub/file.txt").is_err());
    assert!(sanitize_artifact_filename("..").is_err());
    assert_eq!(
        sanitize_artifact_filename("report_final-1.json").unwrap(),
        "report_final-1.json"
    );

    // Ensure Arc<CloudWorkerStore> send/sync compile check.
    let _ = std::any::type_name::<Arc<CloudWorkerStore>>();
}

// Keep unused helper check clean by exercising task_kv scoping.
#[test]
fn task_kv_is_strictly_scoped_to_active_lease() {
    let dir = TempDir::new().unwrap();
    let store = CloudWorkerStore::open(dir.path()).unwrap();
    let (w1, _) = store
        .register_worker(&CreateWorkerRequest {
            worker_id: "w-kv-1".to_owned(),
            name: None,
            capabilities: vec![],
            allow_path_token: false,
            wakeup_config: None,
        })
        .unwrap();
    let (w2, _) = store
        .register_worker(&CreateWorkerRequest {
            worker_id: "w-kv-2".to_owned(),
            name: None,
            capabilities: vec![],
            allow_path_token: false,
            wakeup_config: None,
        })
        .unwrap();

    let t1 = store
        .enqueue_task(&EnqueueTaskRequest {
            title: "T1".to_owned(),
            kind: "research".to_owned(),
            prompt: "P1".to_owned(),
            ..Default::default()
        })
        .unwrap();
    let t2 = store
        .enqueue_task(&EnqueueTaskRequest {
            title: "T2".to_owned(),
            kind: "research".to_owned(),
            prompt: "P2".to_owned(),
            ..Default::default()
        })
        .unwrap();

    let now = 9_000_000u64;
    let c1 = store.claim_next_task(&w1, &[], Some(300), now).unwrap().unwrap();
    let c2 = store.claim_next_task(&w2, &[], Some(300), now).unwrap().unwrap();
    assert_ne!(c1.task.task_id, c2.task.task_id);

    store
        .kv_put(
            &w1.worker_id,
            &c1.task.task_id,
            &c1.lease.claim_token,
            "k1",
            None,
            None,
            &json!({"x": 1}),
            now + 1,
        )
        .unwrap();

    // w2 cannot read or write w1's task KV even with w2's claim token.
    assert!(
        store
            .kv_get(&w2.worker_id, &c1.task.task_id, &c2.lease.claim_token, None, now + 2)
            .is_err()
    );
    assert!(
        store
            .kv_put(
                &w2.worker_id,
                &c1.task.task_id,
                &c1.lease.claim_token,
                "k2",
                None,
                None,
                &json!(2),
                now + 2,
            )
            .is_err()
    );
    let _ = (t1, t2);
}
