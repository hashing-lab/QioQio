use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_daemon::{
    AttachOptions, AttachTarget, BackendNotification, DaemonHostConfig, DaemonResult,
    DaemonSessionBackend, IpcEndpoint, MissionQueueConfig, MissionQueueStore, MissionScheduler,
    MissionSchedulerConfig, MissionStatus, MissionUnitExecutor, MissionUnitRecord,
    MockSessionBackend, PauseStateSignal, ServerFrame, UnitLaunchContext, UnitLaunchMode,
    UnitRunOutcome, UnitStatus, UnitTerminationReason, async_trait, attach_session,
};
use qioqio_cloud_worker::{
    CloudWorkerClient, CreateWorkerRequest, EnqueueTaskRequest, OnCompleteMissionSpec, sha256_hex,
};
use qioqio_core::{
    AgentId, EventEnvelope, EventLog, EventPayload, ExecutorKind, JsonlTreeEventLog, SessionId,
    SessionOwnerInfo, SessionWriteLock, probe_active_session_owner,
};
use qioqio_gateway_daemon::ServeOptions;
use qioqiod::{
    CloudWorkerMountConfig, DefaultCloudWorkerMount, HostedSessionManifest,
    HostedSessionManifestEntry, PersistedSessionLifecycleState, SessionRecoveryFactory,
    SubsystemMode, UnifiedDaemonExtensions, UnifiedDaemonOptions, UnifiedDaemonRuntime,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};

async fn raw_http(
    addr: SocketAddr,
    method: &str,
    path_and_query: &str,
    headers: Vec<(&str, String)>,
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    let mut req = format!(
        "{method} {path_and_query} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    tcp.write_all(req.as_bytes()).await.unwrap();
    if !body.is_empty() {
        tcp.write_all(body).await.unwrap();
    }
    tcp.flush().await.unwrap();

    let mut raw = Vec::new();
    tcp.read_to_end(&mut raw).await.unwrap();
    let hdr_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response header terminator");
    let head = String::from_utf8_lossy(&raw[..hdr_end]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("HTTP status code");
    let resp_body = raw[hdr_end + 4..].to_vec();
    (status, head, resp_body)
}

fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then_some(v.trim())
    })
}

fn url_path_and_query(full_url: &str) -> String {
    let after_scheme = full_url.split_once("://").map(|(_, r)| r).unwrap_or(full_url);
    match after_scheme.find('/') {
        Some(idx) => after_scheme[idx..].to_owned(),
        None => "/".to_owned(),
    }
}

async fn mcp_post(
    addr: SocketAddr,
    bearer: &str,
    sid: Option<&str>,
    payload: Value,
) -> (u16, String, Value) {
    let mut headers = vec![
        ("Content-Type", "application/json".to_owned()),
        ("Authorization", format!("Bearer {bearer}")),
    ];
    if let Some(s) = sid {
        headers.push(("Mcp-Session-Id", s.to_owned()));
    }
    let body = serde_json::to_vec(&payload).unwrap();
    let (status, resp_hdrs, bytes) = raw_http(addr, "POST", "/mcp", headers, &body).await;
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, resp_hdrs, json)
}

struct RecoveryBackendFactory {
    sockets_dir: PathBuf,
}

#[async_trait]
impl SessionRecoveryFactory for RecoveryBackendFactory {
    async fn recover_session(
        &self,
        entry: &HostedSessionManifestEntry,
    ) -> Result<
        (
            Arc<dyn DaemonSessionBackend>,
            mpsc::UnboundedReceiver<BackendNotification>,
            DaemonHostConfig,
            IpcEndpoint,
        ),
        qioqiod::UnifiedDaemonError,
    > {
        let sid = SessionId::from_string(&entry.session_id);
        let (backend, rx) = MockSessionBackend::with_jsonl_log(
            sid,
            PathBuf::from(&entry.canonical_events_log),
        )?;
        let ep = IpcEndpoint::UnixSocket(self.sockets_dir.join(format!("{}.sock", entry.session_id)));
        Ok((backend, rx, DaemonHostConfig::default(), ep))
    }
}

/// Deterministic executor simulating a long-running zero-day unit that suspends cleanly on
/// `release_lock = true` on run #1, persists `events.jsonl` + `.head` + `radix_state.json`,
/// and completes cleanly via `ResumeContinue` after `qioqiod` restart.
struct RestartableUnitExecutor {
    suspend_first_run: Arc<Mutex<bool>>,
    launches: Mutex<Vec<(String, String)>>,
}

impl RestartableUnitExecutor {
    fn new(suspend_first_run: bool) -> Arc<Self> {
        Arc::new(Self {
            suspend_first_run: Arc::new(Mutex::new(suspend_first_run)),
            launches: Mutex::new(Vec::new()),
        })
    }

    fn recorded_launches(&self) -> Vec<(String, String)> {
        self.launches.lock().unwrap().clone()
    }
}

#[async_trait]
impl MissionUnitExecutor for RestartableUnitExecutor {
    async fn run_unit(
        &self,
        ctx: UnitLaunchContext,
        mut pause_rx: watch::Receiver<PauseStateSignal>,
    ) -> DaemonResult<UnitRunOutcome> {
        let (mode_name, session_dir, is_resume) = match &ctx.mode {
            UnitLaunchMode::Fresh { session_dir } => ("fresh", session_dir.clone(), false),
            UnitLaunchMode::ResumeContinue { session_dir, .. } => {
                ("resume_continue", session_dir.clone(), true)
            }
            UnitLaunchMode::CleanEpoch { session_dir, .. } => {
                ("clean_epoch", session_dir.clone(), false)
            }
        };
        self.launches
            .lock()
            .unwrap()
            .push((ctx.unit.unit_id.clone(), mode_name.to_owned()));

        std::fs::create_dir_all(&session_dir)?;
        let events_log = session_dir.join("events.jsonl");
        let radix_path = session_dir.join("radix_state.json");

        let log = JsonlTreeEventLog::open_exclusive(
            &events_log,
            SessionOwnerInfo::current("mission-unit", Some(&ctx.unit.unit_id)),
        )
        .map_err(|e| qioqio_daemon::DaemonError::Backend(e.to_string()))?;

        let head_id = if !is_resume {
            let ev1 = EventEnvelope::new(
                None,
                AgentId::from_string("reviewer"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: ctx.effective_prompt.clone(),
                    metadata: BTreeMap::new(),
                },
            );
            let h = log
                .append(ev1)
                .await
                .map_err(|e| qioqio_daemon::DaemonError::Backend(e.to_string()))?;
            std::fs::write(
                &radix_path,
                serde_json::to_string_pretty(&json!({
                    "schema_version": 2,
                    "identities": [],
                    "observations": [],
                    "frontier": [
                        {
                            "surface": "code://src/parser.c#parse_packet",
                            "condition": "input_validation",
                            "vantage": "unauth",
                            "priority": 95,
                            "status": "unexplored",
                            "reopened_by_identity": null,
                            "last_outcome_class": null,
                            "last_evidence_ref": null,
                            "attempts": 0,
                            "reopen_count": 0
                        }
                    ],
                    "verified_assets": [],
                    "telemetry": {
                        "progress_epoch": 1,
                        "last_progress_ms": 1000,
                        "started_at_ms": 900,
                        "total_steps": 1,
                        "stagnation_steps": 0,
                        "stagnation_secs": 0,
                        "stage": "stage2_advisor_active",
                        "stage2_entered_ms": 950,
                        "advisor_absorbed_ms": null,
                        "frontier_covered": 0,
                        "frontier_total": 1,
                        "verified_goals": 0,
                        "target_goals": 0,
                        "advisor_invocations": 0,
                        "last_advisor_call_ms": null,
                        "requeue_count": 0,
                        "yield_requested": false,
                        "suspend_requested": true
                    },
                    "pending_advice": []
                }))
                .unwrap(),
            )?;
            Some(h)
        } else {
            // Exact-lineage resume: append only assistant completion, ZERO extra UserInput!
            let prior_head = log
                .head()
                .await
                .map_err(|e| qioqio_daemon::DaemonError::Backend(e.to_string()))?;
            let ev2 = EventEnvelope::new(
                prior_head,
                AgentId::from_string("reviewer"),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "mock-model".to_owned(),
                    content: "Verified cloud untrusted artifact findings cleanly.".to_owned(),
                    tool_calls: Vec::new(),
                    usage: qioqio_core::TokenUsage::default(),
                    finish_reason: qioqio_core::FinishReason::Stop,
                    reasoning_content: None,
                    opaque_state: None,
                },
            );
            let h = log
                .append(ev2)
                .await
                .map_err(|e| qioqio_daemon::DaemonError::Backend(e.to_string()))?;
            let mut radix_val: Value =
                serde_json::from_str(&std::fs::read_to_string(&radix_path).unwrap()).unwrap();
            radix_val["telemetry"]["suspend_requested"] = json!(false);
            radix_val["frontier"][0]["status"] = json!("explored");
            std::fs::write(&radix_path, serde_json::to_string_pretty(&radix_val).unwrap())?;
            Some(h)
        };

        let should_wait_pause = {
            let mut g = self.suspend_first_run.lock().unwrap();
            let v = *g;
            *g = false;
            v && !is_resume
        };

        if should_wait_pause {
            // Wait for pause(release_lock=true) signal while holding SessionWriteLock.
            loop {
                let ps = pause_rx.borrow().clone();
                if ps.paused && ps.release_lock {
                    drop(log);
                    return Ok(UnitRunOutcome {
                        termination: UnitTerminationReason::PausedReleaseLock,
                        session_id: Some(format!("unit-sess-{}", ctx.unit.unit_id)),
                        session_dir: Some(session_dir),
                        events_log_path: Some(events_log),
                        head_event_id: head_id.map(|id| id.as_str().to_owned()),
                        radix_state_path: Some(radix_path),
                        tokens_used: 25,
                        active_wall_secs: 1,
                        verified_findings: 0,
                        candidate_findings: 1,
                        compact_asset_index: None,
                    });
                }
                if ps.cancelled || pause_rx.changed().await.is_err() {
                    break;
                }
            }
        }

        drop(log);
        Ok(UnitRunOutcome {
            termination: UnitTerminationReason::Completed,
            session_id: Some(format!("unit-sess-{}", ctx.unit.unit_id)),
            session_dir: Some(session_dir),
            events_log_path: Some(events_log),
            head_event_id: head_id.map(|id| id.as_str().to_owned()),
            radix_state_path: Some(radix_path),
            tokens_used: 50,
            active_wall_secs: 2,
            verified_findings: 1,
            candidate_findings: 0,
            compact_asset_index: None,
        })
    }

    async fn steer_running_unit(&self, _unit: &MissionUnitRecord, _msg: &str) -> DaemonResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn unified_daemon_cloud_worker_mission_bridge_and_cross_restart_recovery_e2e() {
    let home_dir = TempDir::new().unwrap();
    let run_dir = home_dir.path().join("run");
    let sessions_root = home_dir.path().join("mission-sessions");
    let registry_path = run_dir.join("qioqiod-sessions.json");
    let manifest_path = run_dir.join("qioqiod-sessions.manifest.json");
    let missions_db_path = home_dir.path().join("missions.db");
    let cw_data_dir = home_dir.path().join("cloud-workers");
    let admin_token = "qqa_qioqiod_e2e_secret";

    // Create a second session locked by an external writer to verify fail-closed recovery.
    let conflict_log = home_dir.path().join("conflict-sess/events.jsonl");
    let external_lock = {
        let lock = Arc::new(
            SessionWriteLock::try_acquire(
                &conflict_log,
                SessionOwnerInfo::current("external-owner", Some("s-conflict")),
            )
            .unwrap(),
        );
        let log = JsonlTreeEventLog::open_with_lock(&conflict_log, Arc::clone(&lock)).unwrap();
        let ev = EventEnvelope::new(
            None,
            AgentId::from_string("main"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "external writer".to_owned(),
                metadata: BTreeMap::new(),
            },
        );
        log.append(ev).await.unwrap();
        lock
    };

    // =========================================================================
    // Boot #1: UnifiedDaemonRuntime + CloudWorkerMount(:0) + MissionScheduler
    // =========================================================================
    let mut rt1 = UnifiedDaemonRuntime::start_with_extensions(
        UnifiedDaemonOptions {
            mode: SubsystemMode::HarnessOnly,
            gateway: ServeOptions::default(),
            session_registry_path: Some(registry_path.clone()),
            remote_hub_bind: None,
        },
        UnifiedDaemonExtensions {
            session_manifest_path: Some(manifest_path.clone()),
            missions_db_path: Some(missions_db_path.clone()),
            ..UnifiedDaemonExtensions::default()
        },
    )
    .await
    .unwrap();

    let store1 = Arc::clone(rt1.mission_store().unwrap());
    // Re-open with sessions_root for clean session paths.
    let store1_cfg = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(&missions_db_path).with_sessions_root(&sessions_root),
        )
        .unwrap(),
    );
    let exec1 = RestartableUnitExecutor::new(true);
    let sched1 = Arc::new(
        Arc::try_unwrap(MissionScheduler::new(
            Arc::clone(&store1_cfg),
            Arc::clone(&exec1) as Arc<_>,
            MissionSchedulerConfig::default(),
        ))
        .unwrap()
        .with_multi_session(Arc::clone(rt1.harness().unwrap())),
    );
    rt1.register_mission_scheduler(Arc::clone(&sched1));

    // Verify Gateway :18082 is strictly refused by DefaultCloudWorkerMount.
    let mount = Arc::new(DefaultCloudWorkerMount::new(CloudWorkerMountConfig {
        data_dir: cw_data_dir.clone(),
        admin_token: Some(admin_token.to_owned()),
        public_base_url: None,
        default_workdir: home_dir.path().to_path_buf(),
    }));
    let forbidden_err = rt1
        .mount_cloud_worker(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 18082),
            Arc::clone(&mount) as Arc<_>,
        )
        .await
        .unwrap_err();
    assert!(forbidden_err.to_string().contains("18082"));

    // Mount on ephemeral port :0.
    let cw_addr = rt1
        .mount_cloud_worker(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            mount,
        )
        .await
        .unwrap();
    assert_ne!(cw_addr.port(), 0);
    assert_ne!(cw_addr.port(), 18082);

    // Host a main-thread session & attach over IPC to observe MissionSummarySnapshot.
    let main_log = home_dir.path().join("main-sess/events.jsonl");
    {
        let log = JsonlTreeEventLog::open_exclusive(
            &main_log,
            SessionOwnerInfo::current("test", Some("s-main")),
        )
        .unwrap();
        let ev = EventEnvelope::new(
            None,
            AgentId::from_string("main"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "main thread".to_owned(),
                metadata: BTreeMap::new(),
            },
        );
        log.append(ev).await.unwrap();
    }
    let main_sid = SessionId::from_string("s-main");
    let (main_backend, main_rx) =
        MockSessionBackend::with_jsonl_log(main_sid.clone(), main_log.clone()).unwrap();
    let main_ep = IpcEndpoint::UnixSocket(run_dir.join("s-main.sock"));
    rt1.host_session(main_backend, main_rx, DaemonHostConfig::default(), main_ep.clone())
        .await
        .unwrap();
    let mut attached = attach_session(AttachTarget::Ipc(main_ep), AttachOptions::default())
        .await
        .unwrap();

    // Complete a Cloud Worker task triggering `on_complete_enqueue_mission`.
    let cw_client = CloudWorkerClient::new(format!("http://{cw_addr}"), admin_token).unwrap();
    let worker = cw_client
        .register_worker(&CreateWorkerRequest {
            worker_id: "cw-qioqiod-1".to_owned(),
            name: Some("Cloud Worker".to_owned()),
            capabilities: vec!["audit".to_owned()],
            allow_path_token: false,
            wakeup_config: None,
        })
        .await
        .unwrap();
    let wtok = worker.worker_token;

    let task = cw_client
        .enqueue_task(&EnqueueTaskRequest {
            title: "Remote taint trace".to_owned(),
            kind: "audit".to_owned(),
            prompt: "Scan remote bundle".to_owned(),
            required_tags: vec!["audit".to_owned()],
            on_complete_enqueue_mission: Some(OnCompleteMissionSpec {
                title: "Verify remote taint".to_owned(),
                prompt: "Audit src/parser.c using untrusted remote trace".to_owned(),
                scenario_profile: Some("zero-day-audit".to_owned()),
                vantage: Some("unauth".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();

    // Claim + upload + submit via MCP.
    let (_, hdrs, _) = mcp_post(
        cw_addr,
        &wtok,
        None,
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
    )
    .await;
    let mcp_sid = header_value(&hdrs, "Mcp-Session-Id").unwrap().to_owned();
    let (_, _, claim_resp) = mcp_post(
        cw_addr,
        &wtok,
        Some(&mcp_sid),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "task_claim", "arguments": {}}}),
    )
    .await;
    let claim_tok = claim_resp["result"]["structuredContent"]["task"]["claim_token"]
        .as_str()
        .unwrap()
        .to_owned();

    let payload = b"untrusted-remote-trace-json";
    let sha = sha256_hex(payload);
    let (_, _, up_init) = mcp_post(
        cw_addr,
        &wtok,
        Some(&mcp_sid),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "task_artifact_upload_init", "arguments": {"task_id": task.task_id, "claim_token": claim_tok, "filename": "trace.json", "size_bytes": payload.len(), "sha256": sha}}}),
    )
    .await;
    let art_id = up_init["result"]["structuredContent"]["artifact_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let up_path_q = url_path_and_query(
        up_init["result"]["structuredContent"]["upload_url"]
            .as_str()
            .unwrap(),
    );
    let (up_st, _, _) = raw_http(cw_addr, "PUT", &up_path_q, vec![], payload).await;
    assert_eq!(up_st, 200);

    let (_, _, sub_resp) = mcp_post(
        cw_addr,
        &wtok,
        Some(&mcp_sid),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "task_submit", "arguments": {"task_id": task.task_id, "claim_token": claim_tok, "summary_markdown": "Found sink in parse_packet", "artifact_ids": [art_id]}}}),
    )
    .await;
    let mission_id = sub_resp["result"]["structuredContent"]["enqueued_mission_id"]
        .as_str()
        .expect("on_complete_enqueue_mission must create a mission")
        .to_owned();

    // Verify MissionQueueStore created an `untrusted` mission and emitted MissionSummarySnapshot.
    let mission = store1.get_mission(&mission_id).unwrap().unwrap();
    assert_eq!(mission.provenance, "untrusted");
    assert_eq!(mission.source_cloud_task_id.as_deref(), Some(task.task_id.as_str()));

    let mut saw_snapshot = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(Some(frame))) =
            tokio::time::timeout(Duration::from_millis(300), attached.recv()).await
            && let ServerFrame::MissionSummarySnapshot(snap) = frame
            && snap.mission_id.as_deref() == Some(mission_id.as_str())
        {
            assert_eq!(snap.units.len(), 1);
            saw_snapshot = true;
            break;
        }
    }
    assert!(saw_snapshot, "expected MissionSummarySnapshot frame on attached IPC client");
    let cw_tasks = (rt1.cloud_tasks_provider().unwrap())();
    assert!(
        cw_tasks.iter().any(|t| {
            t.task_id == task.task_id
                && t.provenance.as_deref() == Some("untrusted")
                && t.artifact_count == 1
                && t.enqueued_mission_id.as_deref() == Some(mission_id.as_str())
        }),
        "cloud_tasks_provider must expose completed untrusted task linked to mission: {cw_tasks:?}"
    );

    // Wait for unit #1 to start and emit events.jsonl + radix_state.json, then cold suspend (release_lock=true).
    let unit_id = store1.list_units(&mission_id).unwrap()[0].unit_id.clone();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !exec1.recorded_launches().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    sched1.pause_unit(&mission_id, &unit_id, true).await.unwrap();
    let unit_after_pause = store1_cfg.get_unit(&unit_id).unwrap().unwrap();
    assert_eq!(unit_after_pause.status, UnitStatus::Suspended);
    let unit_log = PathBuf::from(unit_after_pause.events_log_path.as_ref().unwrap());
    let unit_radix = PathBuf::from(unit_after_pause.radix_state_path.as_ref().unwrap());
    assert!(probe_active_session_owner(&unit_log).is_none(), "cold suspend must release SessionWriteLock");

    // Record conflict-locked session into manifest to verify fail-closed recovery on restart.
    rt1.record_session_manifest(HostedSessionManifestEntry {
        session_id: "s-conflict".to_owned(),
        workdir: home_dir.path().display().to_string(),
        session_dir: conflict_log.parent().unwrap().display().to_string(),
        canonical_events_log: conflict_log.display().to_string(),
        profile_name: "zero-day-audit".to_owned(),
        ipc_target_hint: None,
        lifecycle_state: PersistedSessionLifecycleState::Active,
        last_head_event_id: None,
        active_mission_id: None,
        updated_at_ms: 10,
    })
    .await;

    // Verify manifest contains zero plaintext secrets.
    let manifest_raw = std::fs::read_to_string(&manifest_path).unwrap();
    assert!(!manifest_raw.contains(admin_token));
    for forbidden in ["auth_token", "api_key", "bearer_token", "client_secret"] {
        assert!(!manifest_raw.contains(forbidden));
    }

    attached.detach().await.unwrap();
    assert_eq!(rt1.shutdown().await.unwrap(), 0);

    // =========================================================================
    // Boot #2: Restart UnifiedDaemonRuntime against the same $QIOQIO_HOME
    // =========================================================================
    let store2 = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(&missions_db_path).with_sessions_root(&sessions_root),
        )
        .unwrap(),
    );
    let exec2 = RestartableUnitExecutor::new(false);
    let sched2 = MissionScheduler::new(
        Arc::clone(&store2),
        Arc::clone(&exec2) as Arc<_>,
        MissionSchedulerConfig::default(),
    );

    let mut rt2 = UnifiedDaemonRuntime::start_with_extensions(
        UnifiedDaemonOptions {
            mode: SubsystemMode::HarnessOnly,
            gateway: ServeOptions::default(),
            session_registry_path: Some(registry_path),
            remote_hub_bind: None,
        },
        UnifiedDaemonExtensions {
            session_manifest_path: Some(manifest_path.clone()),
            missions_db_path: Some(missions_db_path),
            recovery_factory: Some(Arc::new(RecoveryBackendFactory {
                sockets_dir: run_dir,
            })),
            ..UnifiedDaemonExtensions::default()
        },
    )
    .await
    .unwrap();
    rt2.register_mission_scheduler(Arc::clone(&sched2));

    let recovery = rt2.recover_persisted_sessions().await.unwrap();
    assert!(recovery.recovered.contains(&main_sid));
    assert!(recovery.conflict_skipped.contains(&SessionId::from_string("s-conflict")));

    // Wait for suspended unit to be resumed via ResumeContinue and complete Mission.
    // Note: unit was Suspended (`release_lock=true`), so operator/scheduler resumes it cleanly.
    sched2.resume_unit(&mission_id, &unit_id).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if store2.get_mission(&mission_id).unwrap().unwrap().status == MissionStatus::Completed
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    assert_eq!(exec2.recorded_launches(), vec![(unit_id.clone(), "resume_continue".to_owned())]);

    // Verify events.jsonl, .head, and radix_state.json consistency across restart!
    let log_ro = JsonlTreeEventLog::open_read_only(&unit_log).unwrap();
    let head = log_ro.head().await.unwrap().expect("head committed");
    let lineage = log_ro.lineage(&head).await.unwrap();
    let user_inputs = lineage
        .iter()
        .filter(|ev| matches!(ev.payload, EventPayload::UserInput { .. }))
        .count();
    assert_eq!(user_inputs, 1, "cross-restart ResumeContinue must inject 0 extra UserInput events");
    let radix_after: Value =
        serde_json::from_str(&std::fs::read_to_string(&unit_radix).unwrap()).unwrap();
    assert_eq!(radix_after["telemetry"]["stage"], "stage2_advisor_active");
    assert_eq!(radix_after["telemetry"]["suspend_requested"], false);
    assert_eq!(radix_after["frontier"][0]["status"], "explored");

    let reloaded_manifest = HostedSessionManifest::read_from_path(&manifest_path).unwrap();
    let conflict_entry = reloaded_manifest
        .sessions
        .iter()
        .find(|s| s.session_id == "s-conflict")
        .unwrap();
    assert_eq!(
        conflict_entry.lifecycle_state,
        PersistedSessionLifecycleState::ConflictSkipped
    );

    drop(external_lock);
    assert_eq!(rt2.shutdown().await.unwrap(), 0);
}
