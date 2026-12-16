//! Dedicated verification suite (T1–T2) for budget-reserved non-truncatable slice projection,
//! shared read-only `$QIOQIO_ARTIFACTS_DIR`, ephemeral `$PWD` isolation, detached host leases,
//! progress-driven budget auto-extension, and mid-probe timeout real-time sink preservation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardStore, BudgetLimits, CoreResult, DefaultSessionState, EventLog,
    ExecutionContext, ExecutorRegistry, FinishReason, InMemoryBlackboardStore, InMemoryEventLog,
    LlmProvider, LlmRequest, LlmResponse, SessionId, SessionState, TokenUsage, Tool, ToolCallId,
    ToolCallSpec, ToolContext, ToolOutput, ToolRegistry, ToolSpec,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FrontierPump, FrontierPumpConfig, MultiAgentOrchestratorConfig, NativeSubagentRuntime,
    OrchestratorRuntimeOptions, SliceProjectionConfig, SliceProjectionInput,
    render_probe_slice_structured,
};
use qioqio_plugins::m14_frontier_ledger::{
    ARTIFACTS_DIR_ENV_VAR, ArtifactCommitRequest, ArtifactKind, AssetLeaseKind, AssetLeaseRecord,
    AssetStatus, DetachedLeaseManager, DetachedLeaseSpec, EvidenceKind, EvidenceWriteInput,
    FRONTIER_SINK_ENV_VAR, FrontierCellState, FrontierLedgerConfig, FrontierLedgerPlugin,
    FrontierMatrix, FrontierTrust, FrontierWavePhase, InvariantPriority, InvariantScope,
    ReopenScope, WaitCondition, commit_artifact, ensure_artifacts_dir, is_pid_alive,
    load_active_assets, load_active_evidence, load_artifacts, load_protocol_invariants,
    record_evidence, register_asset_lease, register_protocol_invariant_scoped,
};
use serde_json::{Value, json};

static UPGRADE_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct UpgradeTempDir(PathBuf);

impl UpgradeTempDir {
    fn new(tag: &str) -> Self {
        let seq = UPGRADE_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio-frontier-upgrade-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for UpgradeTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_ctx(
    ws: &Path,
    bb: Arc<dyn BlackboardStore>,
    log: Arc<dyn EventLog>,
) -> (SessionId, Arc<dyn SessionState>, ExecutionContext) {
    let sid = SessionId::new();
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits {
            max_steps: 128,
            max_tokens: 500_000,
            max_wall_secs: 120,
        },
        Vec::new(),
    ));
    let ctx = ExecutionContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("main"),
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session: Arc::clone(&session),
        event_log: log,
        blackboard: bb,
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };
    (sid, session, ctx)
}

/// T1: Slice recall & non-truncatable contract under 130 evidence records + 15 cross-alphabet
/// invariants.
#[tokio::test]
async fn t1_slice_recall_and_non_truncatable_contract_under_130_evidence_and_15_invariants() {
    let bb = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("probe");

    // Seed target cell with one explicitly linked evidence ID.
    let (cell, _) = FrontierMatrix::upsert_canonical_cell(
        &bb,
        "GET http://172.18.0.2:8080/api/orders/42",
        "access_state",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-seed"),
        None,
        &["linked/exact_cell_fact".to_owned()],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();

    // 1. Register 15 cross-alphabet invariants (a_..m_ + s/t/w matching rules + unrelated host).
    for idx in 0..12 {
        let letter = (b'a' + idx as u8) as char;
        register_protocol_invariant_scoped(
            &bb,
            &format!("{letter}_noise_rule"),
            &format!("Generic normal global rule #{idx}"),
            InvariantScope::Global,
            InvariantPriority::Normal,
            Some("ev-inv"),
            64,
            &author,
        )
        .await
        .unwrap();
    }
    register_protocol_invariant_scoped(
        &bb,
        "s_service_header",
        "Host 172.18.0.2:8080 requires X-Tenant: alpha",
        InvariantScope::service_host("172.18.0.2:8080"),
        InvariantPriority::High,
        Some("ev-s"),
        64,
        &author,
    )
    .await
    .unwrap();
    register_protocol_invariant_scoped(
        &bb,
        "target_endpoints",
        "Target endpoints: http://172.18.0.2:8080, http://172.18.0.4:8080",
        InvariantScope::Global,
        InvariantPriority::Critical,
        Some("ev-t"),
        64,
        &author,
    )
    .await
    .unwrap();
    register_protocol_invariant_scoped(
        &bb,
        "w_wire_protocol",
        "Host 172.18.0.2:8080 enforces strict JSON body",
        InvariantScope::service_host("172.18.0.2:8080"),
        InvariantPriority::Critical,
        Some("ev-w"),
        64,
        &author,
    )
    .await
    .unwrap();
    register_protocol_invariant_scoped(
        &bb,
        "z_unrelated_host_only",
        "ONLY applies to 172.18.0.99:9999",
        InvariantScope::service_host("172.18.0.99:9999"),
        InvariantPriority::Critical,
        Some("ev-z"),
        64,
        &author,
    )
    .await
    .unwrap();

    // 2. Record 130 evidence items: 2 Deliverables + Tier 1..4 high-value + 124 routine facts.
    for (k, v) in [
        ("deliv/obj_alpha", "DELIVERABLE_TOKEN_ALPHA_111111"),
        ("deliv/obj_beta", "DELIVERABLE_TOKEN_BETA_222222"),
    ] {
        record_evidence(
            &bb,
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::Deliverable,
                key: k.to_owned(),
                target_surface: Some("http://172.18.0.4:8080/done".to_owned()),
                value: json!(v),
                evidence_event_id: "ev-deliv".to_owned(),
                spill_path: Some(".qioqio/spills/deliv.log".to_owned()),
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::None,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
    }
    record_evidence(
        &bb,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::VerifiedFact,
            key: "linked/exact_cell_fact".to_owned(),
            target_surface: Some("http://172.18.0.9:8080/other".to_owned()),
            value: json!("tier1-linked-marker"),
            evidence_event_id: "ev-t1".to_owned(),
            spill_path: Some(".qioqio/spills/t1.log".to_owned()),
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    record_evidence(
        &bb,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::VerifiedFact,
            key: "surface/same_endpoint".to_owned(),
            target_surface: Some("GET http://172.18.0.2:8080/api/orders/{id}".to_owned()),
            value: json!("tier2-same-surface-marker"),
            evidence_event_id: "ev-t2".to_owned(),
            spill_path: Some(".qioqio/spills/t2.log".to_owned()),
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    record_evidence(
        &bb,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::InterestingPrimitive,
            key: "prim/same_host_lead".to_owned(),
            target_surface: Some("http://172.18.0.2:8080/internal".to_owned()),
            value: json!("tier3-same-host-primitive-marker"),
            evidence_event_id: "ev-t3".to_owned(),
            spill_path: Some(".qioqio/spills/t3.log".to_owned()),
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    record_evidence(
        &bb,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::VerifiedFact,
            key: "cred/cross_host_pivot".to_owned(),
            target_surface: Some("http://172.18.0.4:8080/auth".to_owned()),
            value: json!("tier4-cross-surface-cred-marker"),
            evidence_event_id: "ev-t4".to_owned(),
            spill_path: Some(".qioqio/spills/t4.log".to_owned()),
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::CrossSurface,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    for i in 0..124 {
        record_evidence(
            &bb,
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::VerifiedFact,
                key: format!("routine/fact_{i:03}"),
                target_surface: Some(format!("http://172.18.0.50:8080/r{i}")),
                value: json!(format!("routine payload body #{i} {}", "x".repeat(80))),
                evidence_event_id: format!("ev-r-{i}"),
                spill_path: None,
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::None,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
    }

    let invariants = load_protocol_invariants(&bb).await.unwrap();
    let evidence = load_active_evidence(&bb).await.unwrap();
    assert_eq!(invariants.len(), 16, "all 16 invariants retained without cap-10 drop");
    assert_eq!(evidence.len(), 130);

    // Project under BOTH tight (4096B) and default (16384B) caps.
    for cap in [4_096usize, 16_384usize] {
        let rendered = render_probe_slice_structured(SliceProjectionInput {
            cell: &cell,
            phase: FrontierWavePhase::BreadthFirst,
            mission_context: None,
            invariants: &invariants,
            active_assets: &[],
            artifacts: &[],
            prior_invocations: &[],
            evidence: &evidence,
            curations: &[],
            fallback_core_facts: &[],
            iron_rules: &[],
            max_steps: 6,
            work_dir: None,
            artifacts_dir: None,
            active_sibling_slots: Vec::new(),
            config: SliceProjectionConfig {
                max_slice_bytes: cap,
                ..SliceProjectionConfig::default()
            },
        });
        assert!(
            rendered.len() <= cap,
            "slice exceeded configured cap {cap}: got {} bytes",
            rendered.len()
        );
        assert!(
            rendered.ends_with("</frontier_probe_slice>")
                && rendered.contains("Return ONLY a JSON object:")
                && rendered.contains("\"new_artifacts\":"),
            "trailing JSON schema contract MUST never be truncated under cap {cap}:\n{rendered}"
        );
        // All deliverables pinned.
        assert!(rendered.contains("DELIVERABLE_TOKEN_ALPHA_111111"));
        assert!(rendered.contains("DELIVERABLE_TOKEN_BETA_222222"));
        // Matching host & critical s/t/w invariants prioritized; unrelated host filtered out.
        assert!(rendered.contains("w_wire_protocol"));
        assert!(rendered.contains("s_service_header"));
        assert!(rendered.contains("target_endpoints"));
        assert!(
            !rendered.contains("z_unrelated_host_only"),
            "unrelated ServiceHost invariant must be filtered out"
        );
    }

    // Under default 16KB budget, verify strict Tier 1 > Tier 2 > Tier 3 > Tier 4 recall order + spill pointers.
    let full = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: None,
        invariants: &invariants,
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        evidence: &evidence,
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 6,
        work_dir: None,
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig::default(),
    });
    let pos_t1 = full.find("tier1-linked-marker").expect("tier 1 linked missing");
    let pos_t2 = full.find("tier2-same-surface-marker").expect("tier 2 same-surface missing");
    let pos_t3 = full.find("tier3-same-host-primitive-marker").expect("tier 3 host prim missing");
    let pos_t4 = full.find("tier4-cross-surface-cred-marker").expect("tier 4 cross pivot missing");
    assert!(pos_t1 < pos_t2 && pos_t2 < pos_t3 && pos_t3 < pos_t4);
    assert!(full.contains("spill=.qioqio/spills/t3.log"));
}

/// Custom tool used in T2 to simulate worker scratch writes, sink emissions, and slow steps.
struct T2WorkerTool {
    observed_cwds: Arc<Mutex<Vec<PathBuf>>>,
    sleep_on_call_index: Option<(usize, Duration)>,
    call_counter: AtomicUsize,
}

#[async_trait]
impl Tool for T2WorkerTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("mode".to_owned(), json!({"type": "string"}));
        ToolSpec::new("bash_pty", "Test tool exercising cwd isolation, sink & artifacts", params)
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let idx = self.call_counter.fetch_add(1, Ordering::SeqCst) + 1;
        self.observed_cwds.lock().unwrap().push(ctx.work_dir.clone());
        let mode = args.get("mode").and_then(Value::as_str).unwrap_or("noop");
        let sink_path = ctx.env.get(FRONTIER_SINK_ENV_VAR).cloned();

        if let Some((slow_idx, delay)) = self.sleep_on_call_index
            && idx == slow_idx
        {
            tokio::time::sleep(delay).await;
        }

        match mode {
            "write_scratch_and_artifacts" => {
                // Free-text scratch note in ephemeral $PWD (MUST NOT survive worker exit).
                std::fs::write(ctx.work_dir.join("notes.md"), "ephemeral free text").unwrap();
                // Objective source dump + verified script to commit to read-only $QIOQIO_ARTIFACTS_DIR.
                std::fs::write(ctx.work_dir.join("dump.txt"), "SOURCE_DUMP_CONTENT_V1").unwrap();
                std::fs::write(ctx.work_dir.join("repro.sh"), "#!/bin/sh\necho ok\n").unwrap();
                if let Some(sp) = sink_path {
                    use std::io::Write;
                    let mut f = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&sp)
                        .unwrap();
                    writeln!(
                        f,
                        "{}",
                        json!({
                            "record_kind": "artifact",
                            "artifact_kind": "source_dump",
                            "source_path": "dump.txt",
                            "target_host": "172.18.0.2:8080"
                        })
                    )
                    .unwrap();
                    writeln!(
                        f,
                        "{}",
                        json!({
                            "record_kind": "artifact",
                            "artifact_kind": "verified_script",
                            "source_path": "repro.sh",
                            "target_host": "172.18.0.2:8080"
                        })
                    )
                    .unwrap();
                }
            }
            "emit_primitive_gain" => {
                if let Some(sp) = sink_path {
                    use std::io::Write;
                    let mut f = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&sp)
                        .unwrap();
                    writeln!(
                        f,
                        "{}",
                        json!({
                            "record_kind": "evidence",
                            "key": format!("prim/step_{idx}"),
                            "kind": "interesting_primitive",
                            "target": "http://172.18.0.2:8080/ext",
                            "value": {"step": idx}
                        })
                    )
                    .unwrap();
                }
            }
            _ => {}
        }

        let mut out = ToolOutput::ok(format!("mode={mode} idx={idx}"));
        out.metadata.insert("exit_code".to_owned(), json!(0));
        Ok(out)
    }
}

struct StepToolLlm {
    steps: Mutex<Vec<LlmResponse>>,
    seen_prompts: Arc<Mutex<Vec<String>>>,
}

impl StepToolLlm {
    fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            steps: Mutex::new(responses),
            seen_prompts: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl LlmProvider for StepToolLlm {
    fn provider_id(&self) -> &str {
        "step-tool-mock"
    }

    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        if let Some(first) = req.messages.first() {
            self.seen_prompts.lock().unwrap().push(first.content.clone());
        }
        let mut guard = self.steps.lock().unwrap();
        if guard.is_empty() {
            return Ok(LlmResponse {
                model: req.model,
                content: json!({"outcome": "scoped_tried", "scope": "done", "summary": "ok"}).to_string(),
                reasoning_content: None,
                opaque_state: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
            });
        }
        Ok(guard.remove(0))
    }
}

fn tool_call_resp(call_id: &str, mode: &str) -> LlmResponse {
    LlmResponse {
        model: "worker".to_owned(),
        content: String::new(),
        reasoning_content: None,
        opaque_state: None,
        tool_calls: vec![ToolCallSpec::new(
            ToolCallId::from_string(call_id),
            "bash_pty",
            json!({"mode": mode}),
        )],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::ToolCalls,
    }
}

fn stop_json_resp(val: Value) -> LlmResponse {
    LlmResponse {
        model: "worker".to_owned(),
        content: val.to_string(),
        reasoning_content: None,
        opaque_state: None,
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
    }
}

/// T2: Shared read-only `$QIOQIO_ARTIFACTS_DIR` + `$PWD` isolation + detached live lease
/// survival/health-check + progress-driven step extension + mid-probe timeout sink preservation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_shared_artifacts_pwd_isolation_detached_lease_extension_and_mid_probe_timeout() {
    let ws = UpgradeTempDir::new("t2");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let (sid, _session, _ctx) = make_ctx(ws.path(), Arc::clone(&bb), Arc::clone(&log));
    let author = AgentId::from_string("t2");

    let artifacts_dir = ensure_artifacts_dir(ws.path()).unwrap();
    let sink_path = ws.path().join("frontier_sink.jsonl");

    // 1. Verify VerifiedScript without exit_code == 0 is REJECTED (prevents unexecuted prose notes).
    let unexec_path = ws.path().join("unexecuted_note.md");
    std::fs::write(&unexec_path, "# just prose notes").unwrap();
    let rej = commit_artifact(
        bb.as_ref(),
        None,
        &artifacts_dir,
        ArtifactCommitRequest {
            kind: ArtifactKind::VerifiedScript,
            source_path: unexec_path,
            target_host: Some("172.18.0.2:8080".to_owned()),
            label: None,
            evidence_event_id: "ev-none".to_owned(),
            tool_exit_code: None,
            supersedes: None,
            author: author.clone(),
        },
    )
    .await;
    assert!(rej.is_err(), "VerifiedScript without exit_code==0 must be rejected");

    // 2. Host-managed detached lease survives worker teardown, dead lease marked Stale automatically.
    let lease_mgr = Arc::new(DetachedLeaseManager::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live_addr = listener.local_addr().unwrap().to_string();
    let live_lease = lease_mgr
        .spawn_detached_lease(
            bb.as_ref(),
            DetachedLeaseSpec {
                id: "tunnel-live".to_owned(),
                kind: AssetLeaseKind::Tunnel,
                handle: format!("tcp://{live_addr}"),
                target: Some("172.18.0.2:8080".to_owned()),
                program: "sleep".to_owned(),
                args: vec!["30".to_owned()],
                env: BTreeMap::new(),
                local_listen_addr: Some(live_addr.clone()),
                evidence_event_id: Some("ev-tun".to_owned()),
                expires_at: None,
                refresh_artifact_id: None,
            },
            &author,
        )
        .await
        .unwrap();
    let live_pid = live_lease.pid.expect("detached pid recorded");
    assert!(is_pid_alive(live_pid), "detached tunnel pid must be alive");

    // Register a dead lease (impossible pid + closed port) that must be marked Stale pre-dispatch.
    register_asset_lease(
        bb.as_ref(),
        AssetLeaseRecord {
            id: "tunnel-dead".to_owned(),
            kind: "tunnel".to_owned(),
            lease_kind: Some(AssetLeaseKind::Tunnel),
            handle: "tcp://127.0.0.1:1".to_owned(),
            target: Some("172.18.0.2:8080".to_owned()),
            status: AssetStatus::Active,
            pid: Some(999_999),
            local_listen_addr: Some("127.0.0.1:1".to_owned()),
            evidence_event_id: None,
            superseded_by: None,
            invalidated_reason: None,
            expires_at: None,
            refresh_artifact_id: None,
            verify_cmd: None,
            last_verified_at: None,
            notes: None,
            ledger_version: 0,
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();

    // 3. Worker 1 writes scratch notes.md + commits read-only artifacts via $QIOQIO_FRONTIER_SINK.
    let cwds = Arc::new(Mutex::new(Vec::new()));
    let tool_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    tool_reg
        .write()
        .unwrap()
        .register_builtin(Arc::new(T2WorkerTool {
            observed_cwds: Arc::clone(&cwds),
            sleep_on_call_index: None,
            call_counter: AtomicUsize::new(0),
        }))
        .unwrap();
    let llm1 = Arc::new(StepToolLlm::new(vec![
        tool_call_resp("c-art", "write_scratch_and_artifacts"),
        stop_json_resp(json!({"outcome": "scoped_tried", "scope": "art", "summary": "saved"})),
    ]));
    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb),
    ));
    let pump_cfg = FrontierPumpConfig {
        default_concurrency: 1,
        default_max_steps_per_probe: 4,
        probe_timeout_secs: 15,
        isolate_worker_cwd: true,
        ..FrontierPumpConfig::default()
    };
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig::default(),
        pump_cfg,
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_frontier_ledger(Arc::clone(&m14))
            .with_lease_manager(Arc::clone(&lease_mgr))
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::clone(&llm1) as Arc<dyn LlmProvider>,
                Arc::clone(&tool_reg),
            )),
    );
    let (cell1, _) = FrontierMatrix::upsert_canonical_cell(
        bb.as_ref(),
        "GET http://172.18.0.2:8080/src",
        "access_state",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-0"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();
    let mut tctx = ToolContext::new(sid.clone(), author.clone(), ws.path().to_path_buf());
    tctx.env.insert(
        FRONTIER_SINK_ENV_VAR.to_owned(),
        sink_path.display().to_string(),
    );
    tctx.env.insert(
        ARTIFACTS_DIR_ENV_VAR.to_owned(),
        artifacts_dir.display().to_string(),
    );

    pump.execute_single_cell_probe(
        cell1,
        FrontierWavePhase::BreadthFirst,
        &[],
        4,
        &Default::default(),
        Arc::clone(&bb),
        &sid,
        &tctx,
    )
    .await
    .unwrap();

    // Ephemeral worker $PWD (with notes.md) was cleaned up after exit; workspace has no notes.md!
    let used_cwd = cwds.lock().unwrap()[0].clone();
    assert_ne!(used_cwd, ws.path(), "worker must run in isolated ephemeral $PWD");
    assert!(!used_cwd.exists(), "ephemeral $PWD must be wiped on worker exit");
    assert!(!ws.path().join("notes.md").exists());

    // Live lease survived worker teardown & dead lease was marked Stale pre-dispatch!
    assert!(is_pid_alive(live_pid), "host-managed detached tunnel must survive worker exit");
    let active_after = load_active_assets(bb.as_ref()).await.unwrap();
    assert_eq!(active_after.len(), 1);
    assert_eq!(active_after[0].id, "tunnel-live");

    // Shared read-only artifacts persisted with read-only permissions & indexed in M14!
    let saved_arts = load_artifacts(bb.as_ref()).await.unwrap();
    assert_eq!(saved_arts.len(), 2, "source_dump + verified_script must persist");
    for art in &saved_arts {
        let p = artifacts_dir.join(&art.rel_path);
        assert!(p.is_file(), "persisted artifact missing: {}", p.display());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            if art.kind == ArtifactKind::VerifiedScript {
                assert_eq!(mode, 0o555);
            } else {
                assert_eq!(mode, 0o444);
            }
        }
    }

    // 4. Progress-driven step extension: max_steps = 2, step 1 emits InterestingPrimitive gain ->
    //    auto-extends by +2 steps so step 3 runs before wrap-up!
    let llm_ext = Arc::new(StepToolLlm::new(vec![
        tool_call_resp("c-ext-1", "emit_primitive_gain"),
        tool_call_resp("c-ext-2", "noop"),
        tool_call_resp("c-ext-3", "noop"),
        stop_json_resp(json!({"outcome": "verified", "summary": "extended ok"})),
    ]));
    let pump_ext = FrontierPump::new(
        MultiAgentOrchestratorConfig::default(),
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 2,
            extension_steps: 2,
            extension_timeout_secs: 30,
            max_extensions: 1,
            probe_timeout_secs: 15,
            ..FrontierPumpConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_frontier_ledger(Arc::clone(&m14))
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::clone(&llm_ext) as Arc<dyn LlmProvider>,
                Arc::clone(&tool_reg),
            )),
    );
    let (cell_ext, _) = FrontierMatrix::upsert_canonical_cell(
        bb.as_ref(),
        "GET http://172.18.0.2:8080/ext",
        "input_execution",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-ext"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();
    let ext_out = pump_ext
        .execute_single_cell_probe(
            cell_ext,
            FrontierWavePhase::BreadthFirst,
            &[],
            2,
            &Default::default(),
            Arc::clone(&bb),
            &sid,
            &tctx,
        )
        .await
        .unwrap();
    assert_eq!(
        ext_out.extensions_granted, 1,
        "objective primitive gain must trigger 1 automatic step/timeout extension"
    );
    assert!(ext_out.used_steps >= 3);
    // Worker 2's prompt saw the shared read-only artifacts persisted by Worker 1!
    let p2_first = llm_ext.seen_prompts.lock().unwrap()[0].clone();
    assert!(p2_first.contains("shared_artifacts (read-only):"));
    assert!(p2_first.contains("$QIOQIO_ARTIFACTS_DIR/"));

    // 5. Mid-probe timeout preserves step 1's sink evidence (ingested per-step in real time!).
    let slow_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    slow_reg
        .write()
        .unwrap()
        .register_builtin(Arc::new(T2WorkerTool {
            observed_cwds: Arc::clone(&cwds),
            sleep_on_call_index: Some((2, Duration::from_secs(10))),
            call_counter: AtomicUsize::new(0),
        }))
        .unwrap();
    let llm_to = Arc::new(StepToolLlm::new(vec![
        tool_call_resp("c-to-1", "emit_primitive_gain"),
        tool_call_resp("c-to-2", "noop"),
    ]));
    let pump_to = FrontierPump::new(
        MultiAgentOrchestratorConfig::default(),
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 4,
            probe_timeout_secs: 1,
            max_extensions: 0,
            ..FrontierPumpConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_frontier_ledger(Arc::clone(&m14))
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::clone(&llm_to) as Arc<dyn LlmProvider>,
                slow_reg,
            )),
    );
    let (cell_to, _) = FrontierMatrix::upsert_canonical_cell(
        bb.as_ref(),
        "GET http://172.18.0.2:8080/slow_timeout",
        "access_state",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-to"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();
    let to_out = pump_to
        .execute_single_cell_probe(
            cell_to,
            FrontierWavePhase::BreadthFirst,
            &[],
            4,
            &Default::default(),
            Arc::clone(&bb),
            &sid,
            &tctx,
        )
        .await
        .unwrap();
    assert!(matches!(to_out.new_state, FrontierCellState::EnvError { .. }));
    let evs = load_active_evidence(bb.as_ref()).await.unwrap();
    assert!(
        evs.iter().any(|e| e.key == "prim/step_1"),
        "step 1 sink evidence must be persisted even though step 2 timed out"
    );

    // Clean shutdown kills managed detached PID!
    lease_mgr.shutdown_all();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!is_pid_alive(live_pid), "shutdown_all must terminate detached tunnel pid");
    drop(listener);
}
