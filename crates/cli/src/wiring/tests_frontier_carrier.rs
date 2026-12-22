//! Integration tests for unified carrier root canonicalization, provenance-aware active carrier
//! cardinality across all 3 topologies, and async Synthesizer semantic curation (`merge_cells` &
//! `supersede_evidence`) with replayable `m14_curation` audit events and cold-worker disclosure.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, BudgetLimits, CoreResult, DefaultSessionState, EventLog,
    EventPayload, ExecutionContext, ExecutorRegistry, FinishReason, InMemoryBlackboardStore,
    InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse, SessionId, SessionState, TokenUsage,
    ToolRegistry,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FocusEscalationConfig, FrontierPump, FrontierPumpConfig, MultiAgentOrchestratorConfig,
    NativeSubagentRuntime, OrchestratorRuntimeOptions, ProbeProgressTracker, QueueCompetitionMode,
    SliceProjectionConfig, SliceProjectionInput, SlotGear, SlotGearController,
    render_probe_slice_structured,
};
use qioqio_plugins::m14_frontier_ledger::{
    ArtifactCommitRequest, ArtifactKind, CurationKind, EvidenceKind, EvidenceWriteInput,
    FrontierCellState, FrontierCellUpdate, FrontierLedgerConfig, FrontierLedgerPlugin,
    FrontierMatrix, FrontierSinkRecord, FrontierTrust, FrontierUpdateKind, FrontierWavePhase,
    ReopenScope, WaitCondition, cell_merged_aliases, claim_next_pool_cell_with_carriers,
    commit_artifact, count_active_carriers, ingest_frontier_records, load_active_evidence,
    load_curations_for_target, record_evidence,
};
use serde_json::json;

use super::driver_frontier::{FrontierDriver, FrontierDriverConfig};
use super::driver_frontier_helpers::parse_synthesizer_directive_checked;
use super::driver_frontier_pool::effective_pool_concurrency;

struct LocalTempDir(PathBuf);

impl LocalTempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-carrier-{tag}-{}-{}",
            std::process::id(),
            SessionId::new()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for LocalTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ScriptedCarrierLlm {
    responses: Mutex<VecDeque<String>>,
    seen_prompts: Arc<Mutex<Vec<String>>>,
}

impl ScriptedCarrierLlm {
    fn new(replies: Vec<String>) -> (Self, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                responses: Mutex::new(replies.into()),
                seen_prompts: Arc::clone(&seen),
            },
            seen,
        )
    }
}

#[async_trait]
impl LlmProvider for ScriptedCarrierLlm {
    fn provider_id(&self) -> &str {
        "scripted-carrier"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        if let Some(msg) = request.messages.first() {
            self.seen_prompts.lock().unwrap().push(msg.content.clone());
        }
        let content = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| r#"{"outcome":"verified","summary":"done"}"#.to_owned());
        Ok(LlmResponse {
            content,
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 30,
                cached_tokens: 80,
                ..TokenUsage::default()
            },
            model: request.model,
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

fn confirmed_rec(uri: &str, dim: &str) -> FrontierSinkRecord {
    FrontierSinkRecord {
        uri: uri.to_owned(),
        dims: vec![dim.to_owned()],
        trust: FrontierTrust::Confirmed,
        ..Default::default()
    }
}

#[tokio::test]
async fn test_1_carrier_scheme_path_sub_anchor_coalescing_and_reopen() {
    let tmp = LocalTempDir::new("t1");
    let art_dir = tmp.path().join("artifacts");
    let src_dir = tmp.path().join("tmp");
    std::fs::create_dir_all(&src_dir).unwrap();
    let sample_path = src_dir.join("sample.dat");
    std::fs::write(&sample_path, b"\x7fDAT_PAYLOAD_BYTES_123456").unwrap();

    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("seed");
    let saved = commit_artifact(
        bb.as_ref(),
        None,
        &art_dir,
        ArtifactCommitRequest {
            kind: ArtifactKind::BinarySample,
            source_path: sample_path.clone(),
            target_host: Some("10.0.189.144:9105".to_owned()),
            label: Some("sample.dat".to_owned()),
            evidence_event_id: "ev-art-1".to_owned(),
            tool_exit_code: Some(0),
            supersedes: None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(saved.source_name.as_deref(), Some("sample.dat"));

    let long_anchor = format!("sample.dat::sym_{}", "a".repeat(72));
    let forms = vec![
        confirmed_rec("artifact:sample.dat", "computation_and_transform"),
        confirmed_rec("artifact://sample.dat#section_a", "computation_and_transform"),
        confirmed_rec("file:./sample.dat#section_b", "computation_and_transform"),
        confirmed_rec(&format!("file://{}", sample_path.display()), "computation_and_transform"),
        confirmed_rec("sample.dat::0x4040", "computation_and_transform"),
        confirmed_rec("sample.dat::runtime_trace_tableB", "computation_and_transform"),
        confirmed_rec(&long_anchor, "computation_and_transform"),
    ];
    ingest_frontier_records(bb.as_ref(), &forms, &[], Some("ev-seed"), &author)
        .await
        .unwrap();

    let cells = FrontierMatrix::load_all(bb.as_ref()).await.unwrap();
    assert_eq!(
        cells.len(),
        1,
        "all 7 alias forms must coalesce into 1 canonical cell: {cells:?}"
    );
    let cell = &cells[0];
    assert_eq!(cell.surface_key, "sample.dat");
    assert!(cell.sub_anchors.iter().any(|a| a.as_str() == "section_a"));
    assert!(cell.sub_anchors.iter().any(|a| a.as_str() == "section_b"));
    assert!(cell.sub_anchors.iter().any(|a| a.as_str() == "0x4040"));
    assert!(
        cell.sub_anchors
            .iter()
            .any(|a| a.as_str() == "runtime_trace_tableB")
    );
    assert!(
        cell.sub_anchors
            .iter()
            .any(|a| a.as_str().starts_with("sym_aaaa"))
    );

    // Mark cell ScopedTried, then upsert a brand-new sub-anchor -> must reopen as ReopenCandidate.
    let _ = FrontierMatrix::record_cell_result(
        bb.as_ref(),
        None,
        FrontierCellUpdate::new(
            "artifact:sample.dat",
            "computation_and_transform",
            FrontierUpdateKind::ScopedTried,
            "ev-try-1",
            author.clone(),
        )
        .with_scope("pass_1"),
        3,
    )
    .await
    .unwrap();
    let _ = FrontierMatrix::upsert_canonical_cell(
        bb.as_ref(),
        "sample.dat::new_anchor_z",
        "computation_and_transform",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-reopen"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    let reopened = FrontierMatrix::get_cell(bb.as_ref(), "sample.dat", "computation_and_transform")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        reopened.state,
        FrontierCellState::ReopenCandidate { .. }
    ));
    assert_eq!(
        reopened.reopen_reason.as_deref(),
        Some("new_sub_anchor:new_anchor_z")
    );
}

#[tokio::test]
async fn test_2_multi_directory_same_basename_isolation() {
    let tmp = LocalTempDir::new("t2");
    let art_dir = tmp.path().join("artifacts");
    let src_a = tmp.path().join("src/a");
    let src_b = tmp.path().join("src/b");
    std::fs::create_dir_all(&src_a).unwrap();
    std::fs::create_dir_all(&src_b).unwrap();
    std::fs::write(src_a.join("mod.rs"), b"pub fn a() {}").unwrap();
    std::fs::write(src_b.join("mod.rs"), b"pub fn b() {}").unwrap();

    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("audit");
    for rel in ["src/a/mod.rs", "src/b/mod.rs"] {
        commit_artifact(
            bb.as_ref(),
            None,
            &art_dir,
            ArtifactCommitRequest {
                kind: ArtifactKind::SourceDump,
                source_path: tmp.path().join(rel),
                target_host: None,
                label: Some(rel.to_owned()),
                evidence_event_id: format!("ev-{rel}"),
                tool_exit_code: Some(0),
                supersedes: None,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
    }

    ingest_frontier_records(
        bb.as_ref(),
        &[
            confirmed_rec("src/a/mod.rs", "structure_and_surface"),
            confirmed_rec("src/b/mod.rs", "structure_and_surface"),
        ],
        &[],
        Some("ev-seed"),
        &author,
    )
    .await
    .unwrap();

    let cells = FrontierMatrix::load_all(bb.as_ref()).await.unwrap();
    assert_eq!(cells.len(), 2);
    assert_eq!(
        count_active_carriers(bb.as_ref(), FrontierWavePhase::BreadthFirst)
            .await
            .unwrap(),
        2
    );

    let locked = HashSet::new();
    let mut hosts = HashMap::new();
    let mut carriers = HashMap::new();
    let mut surfs = HashSet::new();
    let first = claim_next_pool_cell_with_carriers(
        bb.as_ref(),
        &author,
        false,
        &locked,
        &hosts,
        &carriers,
        &surfs,
        false,
    )
    .await
    .unwrap()
    .expect("first module claimed");
    *hosts.entry(first.host_key.clone()).or_insert(0) += 1;
    *carriers.entry(first.carrier_key.clone()).or_insert(0) += 1;
    surfs.insert(first.canonical_surface.clone());

    let second = claim_next_pool_cell_with_carriers(
        bb.as_ref(),
        &author,
        false,
        &locked,
        &hosts,
        &carriers,
        &surfs,
        false,
    )
    .await
    .unwrap()
    .expect("second sibling directory module must dispatch concurrently");
    assert_ne!(first.canonical_surface, second.canonical_surface);
}

#[tokio::test]
async fn test_3_topology1_single_host_plus_derived_artifact_folds_to_uncontested_focus() {
    let tmp = LocalTempDir::new("t3");
    let art_dir = tmp.path().join("artifacts");
    let sample = tmp.path().join("sample.dat");
    std::fs::write(&sample, b"PAYLOAD_DATA_9999").unwrap();

    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("seed");
    commit_artifact(
        bb.as_ref(),
        None,
        &art_dir,
        ArtifactCommitRequest {
            kind: ArtifactKind::BinarySample,
            source_path: sample,
            target_host: Some("10.0.189.144:9105".to_owned()),
            label: Some("sample.dat".to_owned()),
            evidence_event_id: "ev-art".to_owned(),
            tool_exit_code: Some(0),
            supersedes: None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();

    ingest_frontier_records(
        bb.as_ref(),
        &[
            confirmed_rec("http://10.0.189.144:9105/fetch", "structure_and_surface"),
            confirmed_rec("GET /status", "state_and_identity"),
            confirmed_rec("artifact:sample.dat", "computation_and_transform"),
            confirmed_rec("sample.dat::0x4040", "computation_and_transform"),
            confirmed_rec("sample.dat::table_b", "runtime_and_trace"),
        ],
        &[],
        Some("ev-seed"),
        &author,
    )
    .await
    .unwrap();

    let active = count_active_carriers(bb.as_ref(), FrontierWavePhase::BreadthFirst)
        .await
        .unwrap();
    assert_eq!(active, 1, "single origin + derived artifact must fold into 1 carrier");
    assert_eq!(effective_pool_concurrency(3, active, true), 1);

    let cfg = FocusEscalationConfig::default();
    let ctrl = SlotGearController::new(
        SlotGear::Focus,
        12,
        180,
        8,
        180,
        2,
        cfg.clone(),
        Arc::new(ProbeProgressTracker::new()),
        None,
    );
    ctrl.set_active_carriers(active);
    let snap = ctrl.snapshot(0);
    assert_eq!(snap.competition_mode, QueueCompetitionMode::Uncontested);
    assert_eq!(snap.step_budget, cfg.uncontested_focus_max_steps);
}

#[tokio::test]
async fn test_4_topology2_three_hosts_with_derived_artifact_preserves_k3_parallelism() {
    let tmp = LocalTempDir::new("t4");
    let art_dir = tmp.path().join("artifacts");
    let sample = tmp.path().join("host1_blob.dat");
    std::fs::write(&sample, b"HOST1_ARTIFACT").unwrap();

    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("seed");
    commit_artifact(
        bb.as_ref(),
        None,
        &art_dir,
        ArtifactCommitRequest {
            kind: ArtifactKind::BinarySample,
            source_path: sample,
            target_host: Some("10.0.0.1:8080".to_owned()),
            label: Some("host1_blob.dat".to_owned()),
            evidence_event_id: "ev-art".to_owned(),
            tool_exit_code: Some(0),
            supersedes: None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();

    ingest_frontier_records(
        bb.as_ref(),
        &[
            confirmed_rec("http://10.0.0.1:8080/fetch", "structure_and_surface"),
            confirmed_rec("artifact:host1_blob.dat", "computation_and_transform"),
            confirmed_rec("host1_blob.dat::0x100", "runtime_and_trace"),
            confirmed_rec("http://10.0.0.2:8080/api", "structure_and_surface"),
            confirmed_rec("http://10.0.0.3:8080/api", "structure_and_surface"),
        ],
        &[],
        Some("ev-seed"),
        &author,
    )
    .await
    .unwrap();

    let active = count_active_carriers(bb.as_ref(), FrontierWavePhase::BreadthFirst)
        .await
        .unwrap();
    assert_eq!(active, 3);
    assert_eq!(effective_pool_concurrency(3, active, true), 3);

    let locked = HashSet::new();
    let mut hosts = HashMap::new();
    let mut carriers = HashMap::new();
    let mut surfs = HashSet::new();
    let mut claimed_carriers = Vec::new();
    for _ in 0..3 {
        let slot = claim_next_pool_cell_with_carriers(
            bb.as_ref(),
            &author,
            false,
            &locked,
            &hosts,
            &carriers,
            &surfs,
            false,
        )
        .await
        .unwrap()
        .expect("3 independent carriers must claim 3 slots");
        *hosts.entry(slot.host_key.clone()).or_insert(0) += 1;
        *carriers.entry(slot.carrier_key.clone()).or_insert(0) += 1;
        surfs.insert(slot.canonical_surface.clone());
        claimed_carriers.push(slot.carrier_key);
    }
    let unique: HashSet<&str> = claimed_carriers.iter().map(String::as_str).collect();
    assert_eq!(
        unique.len(),
        3,
        "carrier-aware fair scheduling must spread K=3 slots across all 3 hosts: {claimed_carriers:?}"
    );
}

#[tokio::test]
async fn test_5_topology3_pure_local_multi_file_workspace_coalesces_per_file() {
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("audit");

    ingest_frontier_records(
        bb.as_ref(),
        &[
            confirmed_rec("src/auth.rs", "structure_and_surface"),
            confirmed_rec("src/auth.rs::verify", "computation_and_transform"),
            confirmed_rec("src/auth.rs#parse", "computation_and_transform"),
            confirmed_rec("src/billing.rs", "structure_and_surface"),
            confirmed_rec("src/router.rs", "structure_and_surface"),
        ],
        &[],
        Some("ev-seed"),
        &author,
    )
    .await
    .unwrap();

    let active = count_active_carriers(bb.as_ref(), FrontierWavePhase::BreadthFirst)
        .await
        .unwrap();
    assert_eq!(active, 3);

    let locked = HashSet::new();
    let mut hosts = HashMap::new();
    let mut carriers = HashMap::new();
    let mut surfs = HashSet::new();
    let mut auth_bundled_aspects = 0usize;
    for _ in 0..3 {
        let slot = claim_next_pool_cell_with_carriers(
            bb.as_ref(),
            &author,
            false,
            &locked,
            &hosts,
            &carriers,
            &surfs,
            false,
        )
        .await
        .unwrap()
        .expect("all 3 distinct local files must dispatch");
        if slot.canonical_surface == "src/auth.rs" {
            auth_bundled_aspects = slot.bundled_aspects().len();
            let all_anchors: HashSet<String> = std::iter::once(&slot.cell)
                .chain(slot.bundled_cells.iter())
                .flat_map(|c| c.sub_anchors.iter().map(|t| t.as_str().to_owned()))
                .collect();
            assert!(all_anchors.contains("verify"));
            assert!(all_anchors.contains("parse"));
        }
        *hosts.entry(slot.host_key.clone()).or_insert(0) += 1;
        *carriers.entry(slot.carrier_key.clone()).or_insert(0) += 1;
        surfs.insert(slot.canonical_surface.clone());
    }
    assert_eq!(
        auth_bundled_aspects, 2,
        "both aspects of src/auth.rs must bundle into one Focus slot"
    );
    // Queue is now empty (no duplicate cold slots for src/auth.rs).
    let extra = claim_next_pool_cell_with_carriers(
        bb.as_ref(),
        &author,
        false,
        &locked,
        &hosts,
        &carriers,
        &surfs,
        false,
    )
    .await
    .unwrap();
    assert!(extra.is_none());
}

#[tokio::test]
async fn test_6_async_synthesizer_curation_audit_events_and_cold_worker_disclosure() {
    // 1. Verify SynthesizerDirective parser accepts merge_cells & supersede_evidence.
    let directive_json = r#"{
      "new_slices": [],
      "new_invariants": [],
      "retire_cells": [],
      "retire_invariants": [],
      "merge_cells": [
        {"from_surface": "legacy_alias.dat", "into_surface": "canonical_item.dat", "reason": "identical artifact hash"}
      ],
      "supersede_evidence": [
        {"old_key": "stale_guess", "superseded_by": "verified_offset", "reason": "contradicted by runtime trace"},
        {"old_key": "verified_deliverable", "reason": "must be ignored by hard redline"}
      ],
      "goal_complete": false,
      "final_summary": "curated duplicate carrier and stale fact"
    }"#;
    let parsed = parse_synthesizer_directive_checked(directive_json).unwrap();
    assert_eq!(parsed.merge_cells.len(), 1);
    assert_eq!(parsed.supersede_evidence.len(), 2);

    // 2. End-to-end FrontierDriver run with PrefixStabilityGuard verifying audit events + disclosure.
    let ws = LocalTempDir::new("t6");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let author = AgentId::from_string("setup");

    // Pre-populate 2 alias cells + 1 VerifiedFact + 1 protected Deliverable.
    let _ = FrontierMatrix::upsert_canonical_cell(
        bb.as_ref(),
        "canonical_item.dat",
        "computation_and_transform",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-0"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    let _ = FrontierMatrix::upsert_canonical_cell(
        bb.as_ref(),
        "legacy_alias.dat::table_b",
        "computation_and_transform",
        0.9,
        FrontierTrust::Confirmed,
        Some("ev-0"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    record_evidence(
        bb.as_ref(),
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::VerifiedFact,
            key: "stale_guess".to_owned(),
            target_surface: Some("canonical_item.dat".to_owned()),
            value: json!("wrong offset"),
            evidence_event_id: "ev-0".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    record_evidence(
        bb.as_ref(),
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::Deliverable,
            key: "verified_deliverable".to_owned(),
            target_surface: Some("canonical_item.dat".to_owned()),
            value: json!("DELIVERABLE-PROTECTED-987654"),
            evidence_event_id: "ev-0".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();

    // Scripted LLM:
    // Call 1 (Worker on canonical_item.dat): records 1 VerifiedFact -> triggers Synthesizer!
    // Call 2 (Synthesizer): emits merge_cells + supersede_evidence!
    // Call 3 (Worker on reopened canonical_item.dat): receives merged_aliases + ledger_curations & verifies!
    let (mock, seen_prompts) = ScriptedCarrierLlm::new(vec![
        r#"{"outcome":"scoped_tried","scope":"pass_1","new_facts":[{"key":"verified_offset","kind":"verified_fact","target":"canonical_item.dat","value":"0x4040"}],"summary":"found offset"}"#.to_owned(),
        directive_json.to_owned(),
        r#"{"outcome":"verified","summary":"done"}"#.to_owned(),
    ]);
    let prefix_guard = Arc::new(PrefixStabilityGuard::new(Arc::new(mock)));
    let guarded_llm: Arc<dyn LlmProvider> = prefix_guard.clone();

    let tool_registry = Arc::new(RwLock::new(ToolRegistry::new()));
    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb),
    ));
    let static_prefix = "Frozen static system prefix for carrier curation test.";
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_static_prefix: static_prefix.to_owned(),
            default_model: "mock".to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        FrontierPumpConfig {
            default_concurrency: 1,
            default_max_steps_per_probe: 4,
            ..FrontierPumpConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions {
            native_runtime: Some(NativeSubagentRuntime {
                llm: Arc::clone(&guarded_llm),
                probe_llm: Some(Arc::clone(&guarded_llm)),
                tier_llms: BTreeMap::new(),
                tier_models: BTreeMap::new(),
                tier_envs: BTreeMap::new(),
                tool_registry: Arc::clone(&tool_registry),
                base_plugins: Vec::new(),
                engine_config: qioqio_core::EngineConfig::default(),
                route_read_only_to_fast_model: false,
                subagent_mux_template: None,
                output_compressor: None,
                subagent_logs_dir: None,
            }),
            frontier_ledger: Some(Arc::clone(&m14)),
            parent_session: Some(Arc::clone(&session)),
            ..OrchestratorRuntimeOptions::default()
        },
    );

    let driver = FrontierDriver::new(
        FrontierDriverConfig {
            scenario_id: "carrier-curation-test".to_owned(),
            static_system_prefix: static_prefix.to_owned(),
            worker_model: "mock".to_owned(),
            synthesizer_model: "mock".to_owned(),
            concurrency: 1,
            max_steps_per_probe: 4,
            max_waves: 4,
            target_flags: 0,
            async_synthesizer: false,
            ..FrontierDriverConfig::default()
        },
        pump,
        Arc::clone(&guarded_llm),
        Arc::clone(&tool_registry),
        Some(m14),
    );

    let exec_ctx = ExecutionContext {
        session_id: sid,
        agent_id: AgentId::from_string("driver"),
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&log),
        blackboard: Arc::clone(&bb),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: Some(tool_registry),
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };

    let (_out, telemetry) = driver
        .run_with_telemetry("Analyze canonical_item.dat", &exec_ctx)
        .await
        .unwrap();
    assert!(telemetry.synthesizer_invocations >= 1);
    assert_eq!(prefix_guard.epoch(), 0, "KV-cache prefix must remain frozen");
    // Verify the live post-curation cold worker actually saw both disclosure markers in its prompt!
    let prompts = seen_prompts.lock().unwrap().clone();
    assert!(
        prompts
            .iter()
            .any(|p| p.contains("merged_aliases: legacy_alias.dat [by:synthesizer")
                && p.contains("ledger_curations (synthesizer — revisable by live tool evidence):")),
        "live post-curation cold worker must receive merged_aliases & ledger_curations: {prompts:?}"
    );

    // Verify cell merge + alias persistence.
    let merged_dest = FrontierMatrix::get_cell(
        bb.as_ref(),
        "canonical_item.dat",
        "computation_and_transform",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(merged_dest.sub_anchors.iter().any(|a| a.as_str() == "table_b"));
    assert_eq!(cell_merged_aliases(&merged_dest), vec!["legacy_alias.dat"]);

    let closed_alias = FrontierMatrix::get_cell(
        bb.as_ref(),
        "legacy_alias.dat",
        "computation_and_transform",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        closed_alias.state,
        FrontierCellState::HardClosed { .. }
    ));

    // Verify stale_guess superseded while Deliverable strictly protected.
    let active_ev = load_active_evidence(bb.as_ref()).await.unwrap();
    assert!(!active_ev.iter().any(|e| e.key == "stale_guess"));
    assert!(active_ev.iter().any(|e| e.key == "verified_deliverable"));

    // Verify replayable `m14_curation` audit events (full JSON in diagnostics + BlackboardMutation).
    let events = log.all_events().await.unwrap();
    let curation_events: Vec<serde_json::Value> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::VerificationResult {
                verifier,
                diagnostics,
                ..
            } if verifier == "m14_curation" => diagnostics
                .first()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()),
            _ => None,
        })
        .collect();
    assert!(
        curation_events.iter().any(|d| d.get("kind") == Some(&json!("merge_cells"))),
        "missing merge_cells m14_curation audit event: {curation_events:?}"
    );
    assert!(
        curation_events
            .iter()
            .any(|d| d.get("kind") == Some(&json!("supersede_evidence"))),
        "missing supersede_evidence m14_curation audit event: {curation_events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::BlackboardMutation { key, .. } if key.starts_with("frontier/curation/")
        )),
        "missing BlackboardMutation for persisted curation record"
    );

    // Verify cold-worker slice honestly discloses merged_aliases + ledger_curations.
    let curations = load_curations_for_target(bb.as_ref(), "canonical_item.dat", None, 4)
        .await
        .unwrap();
    assert!(curations.iter().any(|c| c.kind == CurationKind::MergeCells));
    assert!(
        curations
            .iter()
            .any(|c| c.kind == CurationKind::SupersedeEvidence)
    );
    let rendered = render_probe_slice_structured(SliceProjectionInput {
        cell: &merged_dest,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: Some("Analyze canonical_item.dat"),
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        evidence: &active_ev,
        curations: &curations,
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 12,
        work_dir: Some(ws.path()),
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig::default(),
    });
    assert!(
        rendered.contains("merged_aliases: legacy_alias.dat [by:synthesizer"),
        "cold worker slice must disclose merged aliases:\n{rendered}"
    );
    assert!(
        rendered.contains("ledger_curations (synthesizer — revisable by live tool evidence):"),
        "cold worker slice must disclose synthesizer curations:\n{rendered}"
    );
    assert!(rendered.contains("stale_guess -> verified_offset"));
}

#[test]
fn focus_outer_wall_cap_clamps_uncontested_slot_and_preserves_synthesizer_headroom() {
    use qioqio_plugins::m11_multi_agent_orchestrator::{
        FocusEscalationConfig, ProbeProgressTracker, SlotGear, SlotGearController,
    };

    let progress = Arc::new(ProbeProgressTracker::new());
    let ctrl = SlotGearController::new(
        SlotGear::Focus,
        12,
        180,
        4,
        120,
        2,
        FocusEscalationConfig::default(),
        progress,
        None,
    )
    .with_outer_wall_cap_secs(Some(1_020));
    ctrl.set_active_carriers(1);
    assert_eq!(
        ctrl.current_wall_budget_secs(),
        1_020,
        "uncontested Focus wall budget must be clamped by outer cap instead of 1800s"
    );
    assert_eq!(
        ctrl.deadlock_safety_cap_secs(),
        1_200,
        "deadlock safety cap must remain tightly bounded above outer cap"
    );

    let ws = LocalTempDir::new("wall-cap");
    let (synth_raw, _) = ScriptedCarrierLlm::new(vec![]);
    let synth_llm: Arc<dyn LlmProvider> = Arc::new(synth_raw);
    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig::default(),
        FrontierPumpConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default(),
    );
    let mut cfg = FrontierDriverConfig::default();
    cfg.budget.max_wall_secs = 1_200;
    cfg.synthesizer_timeout_secs = 180;
    let driver = FrontierDriver::new(cfg, pump, synth_llm, reg, None);
    assert_eq!(
        driver.compute_slot_wall_budget_cap(std::time::Duration::from_secs(0)),
        Some(1_080)
    );
    assert_eq!(
        driver.compute_slot_wall_budget_cap(std::time::Duration::from_secs(300)),
        Some(780)
    );
    let _ = ws.path();
}

#[tokio::test]
async fn frontier_driver_does_not_auto_register_target_endpoints_invariant() {
    use qioqio_plugins::m14_frontier_ledger::load_protocol_invariants;

    let ws = LocalTempDir::new("no-target-endpoints-inv");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let exec_ctx = ExecutionContext {
        session_id: sid,
        agent_id: AgentId::from_string("driver"),
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::clone(&bb),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: Default::default(),
        cancel_rx: None,
    };

    let (worker_raw, _) = ScriptedCarrierLlm::new(vec![
        r#"{"outcome":"verified","summary":"done"}"#.to_owned(),
    ]);
    let worker_llm: Arc<dyn LlmProvider> = Arc::new(worker_raw);
    let (synth_raw, _) = ScriptedCarrierLlm::new(vec![
        r#"{"goal_reached":true,"final_summary":"done"}"#.to_owned(),
    ]);
    let synth_llm: Arc<dyn LlmProvider> = Arc::new(synth_raw);
    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig::default(),
        FrontierPumpConfig::default(),
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_frontier_pump_config(FrontierPumpConfig::default())
            .with_native_runtime(NativeSubagentRuntime::new(worker_llm, Arc::clone(&reg))),
    );
    let cfg = FrontierDriverConfig {
        max_waves: 1,
        concurrency: 1,
        auto_seed_code_surfaces: false,
        ..FrontierDriverConfig::default()
    };
    let driver = FrontierDriver::new(cfg, pump, synth_llm, reg, None);

    let _ = driver
        .run("Inspect target endpoint http://10.0.189.144:9105 for artifacts", &exec_ctx)
        .await
        .unwrap();
    let invariants = load_protocol_invariants(bb.as_ref()).await.unwrap();
    assert!(
        !invariants.iter().any(|i| i.key == "target_endpoints"),
        "driver must not auto-pollute ProtocolInvariants with raw target_endpoints: {invariants:?}"
    );
}

#[test]
fn cyber_tsecbench_profile_resolves_glm5_reasoning_guard_and_prohibitions() {
    use qioqio_profiles::{FiveLayerSources, ProfileLoader, ProfileSource};

    let profile_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../profiles/scenarios/cyber-tsecbench.toml");
    let scenario_src = ProfileSource::file(profile_path);
    let loaded = ProfileLoader::load_five_layer(&FiveLayerSources {
        user: None,
        model: None,
        scenario: Some(&scenario_src),
        project_overlays: &[],
        cli_overlays: &[],
        cli_overrides: None,
    })
    .expect("load cyber-tsecbench via 5-layer ProfileLoader");
    let custom_prohib = vec!["CUSTOM_GUARD_RULE".to_owned()];
    let cfg = super::model_override::effective_reasoning_phase_guard_config_for_profile_with_prohibitions(
        &loaded.profile,
        &custom_prohib,
    );
    let eff = cfg.effective_for_model("glm-5.3");
    assert_eq!(eff.focus.max_reasoning_chars, 120_000);
    assert_eq!(eff.focus.max_reasoning_secs, 0);
    assert_eq!(eff.probe.max_reasoning_chars, 100_000);
    assert_eq!(eff.probe.max_reasoning_secs, 0);
    assert!(eff.supervisor.enabled);
    assert_eq!(eff.supervisor.probe_check_chars, 16_000);
    assert_eq!(eff.supervisor.focus_check_chars, 24_000);
    assert_eq!(eff.repetition.warmup_chars, 6_000);
    assert_eq!(eff.prohibitions, custom_prohib);
}

#[tokio::test]
async fn synth_new_slices_rfc3986_relative_route_normalization_uses_sole_ledger_origin() {
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("seed");

    // Seed ONE remote origin in the ledger; goal_prompt deliberately contains NO host/URL.
    ingest_frontier_records(
        bb.as_ref(),
        &[confirmed_rec(
            "https://203.0.113.50:8443/root",
            "structure_and_surface",
        )],
        &[],
        Some("ev-seed"),
        &author,
    )
    .await
    .unwrap();

    let mut synth_slices = vec![
        confirmed_rec("PROPFIND /dav/items?z=1&a=2", "dataflow_and_input"),
        confirmed_rec("/v2/health", "structure_and_surface"),
        confirmed_rec("QUERY /graph", "state_and_identity"),
        confirmed_rec("https://203.0.113.50:8443/explicit", "structure_and_surface"),
        confirmed_rec("local_helper.py", "computation_and_transform"),
    ];

    super::driver_frontier_pool::normalize_synth_new_slices_for_ledger(
        bb.as_ref(),
        &mut synth_slices,
        "Audit the target service without repeating host literals",
    )
    .await;

    assert_eq!(
        synth_slices[0].uri,
        "PROPFIND https://203.0.113.50:8443/dav/items?a&z"
    );
    assert_eq!(synth_slices[1].uri, "https://203.0.113.50:8443/v2/health");
    assert_eq!(synth_slices[2].uri, "QUERY https://203.0.113.50:8443/graph");
    assert_eq!(synth_slices[3].uri, "https://203.0.113.50:8443/explicit");
    assert_eq!(synth_slices[4].uri, "local_helper.py");
    assert_eq!(
        synth_slices[4]
            .meta
            .as_ref()
            .and_then(|m| m.get("origin_host"))
            .and_then(|v| v.as_str()),
        Some("203.0.113.50:8443")
    );

    // Adding a second independent remote host must disable single-origin rewriting (no guessing).
    ingest_frontier_records(
        bb.as_ref(),
        &[confirmed_rec("http://198.51.100.2:8080/other", "structure_and_surface")],
        &[],
        Some("ev-seed-2"),
        &author,
    )
    .await
    .unwrap();
    let mut multi_slices = vec![confirmed_rec("QUERY /ambiguous", "state_and_identity")];
    super::driver_frontier_pool::normalize_synth_new_slices_for_ledger(
        bb.as_ref(),
        &mut multi_slices,
        "Audit services",
    )
    .await;
    assert_eq!(multi_slices[0].uri, "QUERY /ambiguous");

    // Verify SynthesizerDirective parses update_artifact_status cleanly.
    let dir = super::driver_frontier_helpers::parse_synthesizer_directive_checked(
        r#"{"update_artifact_status":[{"artifact_ref":"probe_v1.py","status":"broken","reason":"fails auth"}]}"#,
    )
    .unwrap();
    assert_eq!(dir.update_artifact_status.len(), 1);
    assert_eq!(dir.update_artifact_status[0].artifact_ref, "probe_v1.py");
    assert_eq!(
        dir.update_artifact_status[0].status,
        qioqio_plugins::m14_frontier_ledger::ArtifactStatus::Broken
    );
}
