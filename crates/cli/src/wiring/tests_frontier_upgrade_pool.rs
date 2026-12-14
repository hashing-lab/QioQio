//! Dedicated verification suite (T3–T5) for canonical 5-dimension convergence,
//! lightweight prerequisite waiting, continuous `JoinSet` work-stealing pool + per-host
//! write locks + non-blocking async Synthesizer version guard, and cross-round IP rotation rebind.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardStore, BudgetLimits, CoreResult, DefaultSessionState, EventLog,
    ExecutionContext, ExecutorKind, ExecutorRegistry, FinishReason, InMemoryBlackboardStore,
    InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse, PluginContext, SessionId, SessionState,
    TokenUsage, ToolRegistry,
};
use qioqio_llm::PrefixStabilityGuard;
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FrontierPump, FrontierPumpConfig, MultiAgentOrchestratorConfig, NativeSubagentRuntime,
    OrchestratorRuntimeOptions,
};
use qioqio_plugins::m14_frontier_ledger::{
    AnalysisAspect, AssetLeaseKind, AssetLeaseRecord, AssetStatus, EndpointMutability,
    EvidenceKind, EvidenceWriteInput, FrontierCellState, FrontierCellUpdate, FrontierLedgerConfig,
    FrontierLedgerPlugin, FrontierMatrix, FrontierSinkRecord, FrontierTrust, FrontierUpdateKind,
    InvariantPriority, InvariantScope, ObservedServiceEndpoint, ProbeDisposition, ReopenScope,
    ServiceFingerprint, ServiceIdentityRecord, ShortToken, WaitCondition, current_ledger_version,
    ingest_frontier_records, load_active_assets, load_active_evidence, load_protocol_invariants,
    load_service_identities, record_evidence, register_asset_lease,
    register_protocol_invariant_scoped, register_service_identity,
};
use qioqio_plugins::state_bridge::{StopDecision, StopGateProvider};
use serde_json::json;

use super::driver_frontier::{FrontierDriver, FrontierDriverConfig};

static POOL_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct PoolTempDir(PathBuf);

impl PoolTempDir {
    fn new(tag: &str) -> Self {
        let seq = POOL_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio-frontier-pool-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PoolTempDir {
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

/// T3: 5-dimension convergence & URL/numeric/UUID canonicalization deduplication + baseline
/// unauth probe -> `AuthRequired` -> `AwaitingHigherPrivilege` -> upstream boost -> credential
/// write auto-unlock + stop gate check.
#[tokio::test]
async fn t3_five_dimension_convergence_canonicalization_and_auth_wait_auto_unlock() {
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let ws = PoolTempDir::new("t3");
    let (sid, session, _ctx) = make_ctx(ws.path(), Arc::clone(&bb), Arc::clone(&log));
    let author = AgentId::from_string("t3");

    // 1. Canonicalization & 5-dimension convergence deduplication.
    let rep = ingest_frontier_records(
        bb.as_ref(),
        &[
            FrontierSinkRecord {
                uri: "GET HTTP://Example.COM:8080/users/12345/?b=2&a=1".to_owned(),
                dims: vec!["access_control".to_owned(), "rbac".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: None,
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: Some(json!({"linked_evidence_ids": ["ev-link-1"]})),
            },
            FrontierSinkRecord {
                uri: "GET http://example.com:8080/users/99999?a=9&b=0".to_owned(),
                dims: vec!["access".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: None,
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: Some(json!({"linked_evidence_ids": ["ev-link-2"]})),
            },
            FrontierSinkRecord {
                uri: "GET http://example.com:8080/orders/550e8400-e29b-41d4-a716-446655440000"
                    .to_owned(),
                dims: vec!["input_validation".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: None,
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
            },
            FrontierSinkRecord {
                uri: "GET http://example.com:8080/orders/11111111-2222-3333-4444-555555555555/"
                    .to_owned(),
                dims: vec!["injection".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: None,
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
            },
            // Incompatible leaf query + host-wide Discovery/LateralTrust must be rejected!
            FrontierSinkRecord {
                uri: "GET http://example.com:8080/api/items/42?sort=asc".to_owned(),
                dims: vec!["discovery".to_owned(), "lateral".to_owned()],
                trust: FrontierTrust::Confirmed,
                priority: None,
                priority_tier: None,
                linked_evidence_ids: Vec::new(),
                meta: None,
            },
        ],
        &[],
        Some("ev-seed"),
        &author,
    )
    .await
    .unwrap();
    assert_eq!(rep.cells_created, 2, "numeric/UUID aliases & dim synonyms collapse to 2 cells");
    assert_eq!(rep.rejected_incompatible, 2, "leaf query + discovery/lateral rejected");

    let user_cell = FrontierMatrix::get_cell(
        bb.as_ref(),
        "GET http://example.com:8080/users/{id}?a&b",
        "access_state",
    )
    .await
    .unwrap()
    .expect("canonical numeric cell exists");
    assert_eq!(user_cell.canonical_dimension, Some(AnalysisAspect::StateAndIdentity));
    assert!(user_cell.linked_evidence_ids.contains("ev-link-1"));
    assert!(user_cell.linked_evidence_ids.contains("ev-link-2"));
    assert!(user_cell.intent_tags.contains(&ShortToken::new("access_control").unwrap()));
    assert!(user_cell.intent_tags.contains(&ShortToken::new("rbac").unwrap()));

    // 2. Baseline unauth probe -> AuthRequired -> AwaitingHigherPrivilege -> boost -> auto-unlock.
    let bb2: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    FrontierMatrix::upsert_canonical_cell(
        bb2.as_ref(),
        "GET http://172.18.0.5:8080/panel",
        "access_state",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-p"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::upsert_canonical_cell(
        bb2.as_ref(),
        "POST http://172.18.0.5:8080/login",
        "auth_session",
        0.90,
        FrontierTrust::Confirmed,
        Some("ev-l"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();

    // Reachable restricted surface gets 1 unauth baseline probe first!
    let (_, ranked_before) = FrontierMatrix::peek_ranked_queue(bb2.as_ref()).await.unwrap();
    assert_eq!(ranked_before[0].1.surface_key, "GET http://172.18.0.5:8080/panel");

    // Baseline probe reports explicit AuthRequired -> parks as AwaitingHigherPrivilege + boosts /login.
    let res = FrontierMatrix::record_cell_result(
        bb2.as_ref(),
        None,
        FrontierCellUpdate::new(
            "GET http://172.18.0.5:8080/panel",
            "access_state",
            FrontierUpdateKind::HardClosed,
            "ev-401",
            author.clone(),
        )
        .with_disposition(ProbeDisposition::AuthRequired),
        3,
    )
    .await
    .unwrap();
    assert!(res.rejected_shallow_hard_close);
    assert_eq!(
        res.cell.wait_condition,
        WaitCondition::AwaitingHigherPrivilege {
            target_host: "172.18.0.5:8080".to_owned(),
        }
    );
    let login_cell = FrontierMatrix::get_cell(
        bb2.as_ref(),
        "POST http://172.18.0.5:8080/login",
        "auth_session",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        login_cell
            .active_boosts
            .iter()
            .any(|b| b.reason == qioqio_plugins::m14_frontier_ledger::BoostReason::UnblockPrivilege
                && (b.bonus - 0.25).abs() < 1e-6),
        "upstream auth_session cell must receive a revocable UnblockPrivilege lease (+0.25), got {:?}",
        login_cell.active_boosts
    );
    assert!(
        login_cell.base_priority <= 1.05,
        "base_priority must NOT be permanently inflated by transient auth boosts, got {}",
        login_cell.base_priority
    );

    // Waiting cell is skipped from active dispatch queue while stop gate still blocks!
    let (_, ranked_waiting) = FrontierMatrix::peek_ranked_queue(bb2.as_ref()).await.unwrap();
    assert_eq!(ranked_waiting.len(), 1);
    assert_eq!(ranked_waiting[0].1.surface_key, "POST http://172.18.0.5:8080/login");

    let m14 = FrontierLedgerPlugin::new(FrontierLedgerConfig::default(), Arc::clone(&bb2));
    let pctx = PluginContext {
        session_id: sid,
        agent_id: author.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.path().to_path_buf(),
        work_dir: ws.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::clone(&bb2),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    assert!(
        matches!(m14.check_stop_gate(&pctx).await.unwrap(), StopDecision::Block { .. }),
        "StopGateProvider must block while waiting cells + dispatchable upstream cells exist"
    );

    // Credential write auto-unlocks /panel back to dispatchable ReopenCandidate!
    record_evidence(
        bb2.as_ref(),
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::InterestingPrimitive,
            key: "cred/panel_session".to_owned(),
            target_surface: Some("POST http://172.18.0.5:8080/login".to_owned()),
            value: json!({"cookie": "sid=valid"}),
            evidence_event_id: "ev-login-ok".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::CrossSurface,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    let unlocked = FrontierMatrix::get_cell(
        bb2.as_ref(),
        "GET http://172.18.0.5:8080/panel",
        "access_state",
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(unlocked.wait_condition, WaitCondition::None);
    assert!(unlocked.state.is_dispatchable());
}

/// Concurrent LLM double for T4 measuring overlap, backfill speed, and stale retirement guard.
struct T4PoolLlm {
    host_a_mutating_active: AtomicUsize,
    host_b_mutating_active: AtomicUsize,
    same_host_mutating_overlap: AtomicBool,
    cross_host_mutating_overlap: AtomicBool,
    host_a_slow_finished: AtomicBool,
    fast_backfill_before_slow_done: AtomicBool,
    synth_ran_concurrently: AtomicBool,
    synth_calls: AtomicUsize,
    worker_active_count: AtomicUsize,
}

impl T4PoolLlm {
    fn new() -> Self {
        Self {
            host_a_mutating_active: AtomicUsize::new(0),
            host_b_mutating_active: AtomicUsize::new(0),
            same_host_mutating_overlap: AtomicBool::new(false),
            cross_host_mutating_overlap: AtomicBool::new(false),
            host_a_slow_finished: AtomicBool::new(false),
            fast_backfill_before_slow_done: AtomicBool::new(false),
            synth_ran_concurrently: AtomicBool::new(false),
            synth_calls: AtomicUsize::new(0),
            worker_active_count: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl LlmProvider for T4PoolLlm {
    fn provider_id(&self) -> &str {
        "t4-pool-mock"
    }

    async fn complete(&self, req: LlmRequest) -> CoreResult<LlmResponse> {
        let prompt = req.messages.first().map(|m| m.content.as_str()).unwrap_or("");
        let content = if prompt.contains("<frontier_synthesizer_slice>") {
            let synth_idx = self.synth_calls.fetch_add(1, Ordering::SeqCst);
            if self.worker_active_count.load(Ordering::SeqCst) > 0 {
                self.synth_ran_concurrently.store(true, Ordering::SeqCst);
            }
            tokio::time::sleep(Duration::from_millis(180)).await;
            let retire_cells = if synth_idx == 0 {
                json!([{"surface": "GET http://host-c:8080/raced", "reason": "stale synth retire"}])
            } else {
                json!([])
            };
            json!({
                "new_slices": [],
                "new_invariants": [],
                "retire_cells": retire_cells,
                "retire_invariants": [],
                "goal_complete": false,
                "final_summary": "background synth finished"
            })
            .to_string()
        } else {
            self.worker_active_count.fetch_add(1, Ordering::SeqCst);
            let reply = if prompt.contains("surface_key: POST http://host-a:8080/mutate1") {
                let prev = self.host_a_mutating_active.fetch_add(1, Ordering::SeqCst);
                if prev > 0 {
                    self.same_host_mutating_overlap.store(true, Ordering::SeqCst);
                }
                tokio::time::sleep(Duration::from_millis(260)).await;
                if self.host_b_mutating_active.load(Ordering::SeqCst) > 0 {
                    self.cross_host_mutating_overlap.store(true, Ordering::SeqCst);
                }
                self.host_a_mutating_active.fetch_sub(1, Ordering::SeqCst);
                self.host_a_slow_finished.store(true, Ordering::SeqCst);
                json!({"outcome": "hard_closed", "summary": "host-a mutate1 done"})
            } else if prompt.contains("surface_key: POST http://host-b:8080/mutate1") {
                self.host_b_mutating_active.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(40)).await;
                if self.host_a_mutating_active.load(Ordering::SeqCst) > 0 {
                    self.cross_host_mutating_overlap.store(true, Ordering::SeqCst);
                }
                self.host_b_mutating_active.fetch_sub(1, Ordering::SeqCst);
                json!({
                    "outcome": "verified",
                    "new_facts": [{
                        "key": "lead/host_b",
                        "kind": "interesting_primitive",
                        "target": "POST http://host-b:8080/mutate1",
                        "value": {"hit": true}
                    }],
                    "summary": "host-b fast hit"
                })
            } else if prompt.contains("surface_key: POST http://host-a:8080/mutate2") {
                let prev = self.host_a_mutating_active.fetch_add(1, Ordering::SeqCst);
                if prev > 0 {
                    self.same_host_mutating_overlap.store(true, Ordering::SeqCst);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
                self.host_a_mutating_active.fetch_sub(1, Ordering::SeqCst);
                json!({"outcome": "hard_closed", "summary": "host-a mutate2 serialized ok"})
            } else if prompt.contains("surface_key: GET http://host-c:8080/raced") {
                if !self.host_a_slow_finished.load(Ordering::SeqCst) {
                    self.fast_backfill_before_slow_done.store(true, Ordering::SeqCst);
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
                json!({
                    "outcome": "scoped_tried",
                    "scope": "fresh_scope_after_snapshot",
                    "differential_signal": true,
                    "new_facts": [{
                        "key": "lead/raced_cell_alive",
                        "kind": "verified_fact",
                        "target": "GET http://host-c:8080/raced",
                        "value": {"alive": true}
                    }],
                    "summary": "updated after synth snapshot"
                })
            } else {
                if !self.host_a_slow_finished.load(Ordering::SeqCst) {
                    self.fast_backfill_before_slow_done.store(true, Ordering::SeqCst);
                }
                json!({"outcome": "hard_closed", "summary": "fast slot done"})
            };
            self.worker_active_count.fetch_sub(1, Ordering::SeqCst);
            reply.to_string()
        };

        Ok(LlmResponse {
            model: req.model,
            content,
            reasoning_content: None,
            opaque_state: None,
            tool_calls: Vec::new(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 30,
                cached_tokens: 80,
                ..TokenUsage::default()
            },
            finish_reason: FinishReason::Stop,
        })
    }
}

/// T4: Continuous `JoinSet` pool backfilling fast slots without waiting for slow sibling +
/// cross-host mutating concurrency with per-host write lock + non-blocking background Synthesizer
/// stale `retire_cells` rejected by version guard + `PrefixStabilityGuard` epoch 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t4_continuous_joinset_pool_per_host_lock_async_synth_version_guard_and_prefix_epoch_0() {
    let ws = PoolTempDir::new("t4");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let (_sid, _session, exec_ctx) = make_ctx(ws.path(), Arc::clone(&bb), Arc::clone(&log));
    let author = AgentId::from_string("t4");

    for (surf, dim, prio) in [
        ("POST http://host-a:8080/mutate1", "write", 1.00),
        ("POST http://host-b:8080/mutate1", "write", 0.99),
        ("POST http://host-a:8080/mutate2", "write", 0.98),
        ("GET http://host-c:8080/raced", "access_state", 0.90),
    ] {
        FrontierMatrix::upsert_cell(bb.as_ref(), surf, dim, prio, false, &author)
            .await
            .unwrap();
    }

    let raw_llm = Arc::new(T4PoolLlm::new());
    let guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&raw_llm) as Arc<dyn LlmProvider>,
    ));
    let tool_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb),
    ));
    let shared_prefix = "FROZEN_T4_CONTINUOUS_POOL_PREFIX";
    let pump_cfg = FrontierPumpConfig {
        default_concurrency: 2,
        default_max_steps_per_probe: 4,
        probe_timeout_secs: 15,
        ..FrontierPumpConfig::default()
    };
    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_model: "worker".to_owned(),
            default_static_prefix: shared_prefix.to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        pump_cfg.clone(),
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_max_concurrent_workers(2)
            .with_frontier_pump_config(pump_cfg)
            .with_frontier_ledger(Arc::clone(&m14))
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::clone(&guard) as Arc<dyn LlmProvider>,
                Arc::clone(&tool_reg),
            )),
    );
    let driver = FrontierDriver::new(
        FrontierDriverConfig {
            static_system_prefix: shared_prefix.to_owned(),
            concurrency: 2,
            max_waves: 4,
            max_steps_per_probe: 4,
            async_synthesizer: true,
            ..FrontierDriverConfig::default()
        },
        pump,
        Arc::clone(&guard) as Arc<dyn LlmProvider>,
        tool_reg,
        Some(m14),
    );

    let t0 = Instant::now();
    let (_outcome, tel) = driver
        .run_with_telemetry("Probe host-a, host-b, host-c", &exec_ctx)
        .await
        .unwrap();
    let _elapsed = t0.elapsed();

    assert!(
        !raw_llm.same_host_mutating_overlap.load(Ordering::SeqCst),
        "per-host write lock must NEVER allow two mutating cells on host-a concurrently"
    );
    assert!(
        raw_llm.cross_host_mutating_overlap.load(Ordering::SeqCst),
        "mutating cells on host-a and host-b must run concurrently"
    );
    assert!(
        raw_llm.fast_backfill_before_slow_done.load(Ordering::SeqCst),
        "fast slot must immediately backfill /raced without waiting for slow host-a sibling"
    );
    assert!(
        raw_llm.synth_ran_concurrently.load(Ordering::SeqCst),
        "background Synthesizer must run concurrently while foreground workers are active"
    );
    assert!(
        tel.stale_retirements_skipped >= 1,
        "background Synthesizer stale retire_cells must be skipped by version guard, tel={tel:?}"
    );
    let raced_after = FrontierMatrix::get_cell(
        bb.as_ref(),
        "GET http://host-c:8080/raced",
        "access_state",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        !matches!(raced_after.state, FrontierCellState::HardClosed { .. }),
        "raced cell updated after synth snapshot must NOT be hard_closed by stale synth: {:?}",
        raced_after.state
    );
    assert_eq!(
        guard.epoch(),
        0,
        "PrefixStabilityGuard must remain at epoch 0 across all continuous workers & async Synthesizer"
    );
    assert!(current_ledger_version(bb.as_ref()).await.unwrap() > 0);
}

/// T5: Cross-round container IP rotation swap (`.2` <-> `.4`) atomic auto-rebind preserving
/// cells, host-scoped invariants, and evidence while invalidating prior-round ephemeral leases.
#[tokio::test]
async fn t5_service_ip_rotation_swap_auto_rebind_and_resume_lease_invalidation() {
    let bb = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("resume");

    register_service_identity(
        &bb,
        ServiceIdentityRecord {
            service_id: "svc-web".to_owned(),
            current_endpoint: "172.18.0.2:80".to_owned(),
            previous_endpoints: Vec::new(),
            mutability: EndpointMutability::Volatile,
            fingerprint: ServiceFingerprint {
                open_ports: BTreeSet::from([80]),
                banner_or_title_sig: Some("Alpha Web Portal".to_owned()),
            },
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();
    register_service_identity(
        &bb,
        ServiceIdentityRecord {
            service_id: "svc-api".to_owned(),
            current_endpoint: "172.18.0.4:80".to_owned(),
            previous_endpoints: Vec::new(),
            mutability: EndpointMutability::Volatile,
            fingerprint: ServiceFingerprint {
                open_ports: BTreeSet::from([80, 8443]),
                banner_or_title_sig: Some("Beta API Gateway".to_owned()),
            },
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();

    FrontierMatrix::upsert_canonical_cell(
        &bb,
        "GET http://172.18.0.2:80/web-admin",
        "access_state",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-w1"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::upsert_canonical_cell(
        &bb,
        "POST http://172.18.0.4:80/api/v1/token",
        "auth_session",
        1.0,
        FrontierTrust::Confirmed,
        Some("ev-a1"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    let _ = FrontierMatrix::pop_top_k(&bb, 1, &author).await.unwrap();

    record_evidence(
        &bb,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::InterestingPrimitive,
            key: "prim/web_cookie".to_owned(),
            target_surface: Some("GET http://172.18.0.2:80/web-admin".to_owned()),
            value: json!({"finding": "alpha"}),
            evidence_event_id: "ev-web".to_owned(),
            spill_path: None,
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
            key: "prim/api_header".to_owned(),
            target_surface: Some("POST http://172.18.0.4:80/api/v1/token".to_owned()),
            value: json!({"finding": "beta"}),
            evidence_event_id: "ev-api".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    register_protocol_invariant_scoped(
        &bb,
        "web_rule",
        "172.18.0.2:80 requires X-Web: 1",
        InvariantScope::service_host("172.18.0.2:80"),
        InvariantPriority::High,
        Some("ev-i1"),
        64,
        &author,
    )
    .await
    .unwrap();
    register_protocol_invariant_scoped(
        &bb,
        "api_rule",
        "172.18.0.4:80 requires X-Api: 2",
        InvariantScope::service_host("172.18.0.4:80"),
        InvariantPriority::High,
        Some("ev-i2"),
        64,
        &author,
    )
    .await
    .unwrap();
    register_asset_lease(
        &bb,
        AssetLeaseRecord {
            id: "old-round-tunnel".to_owned(),
            kind: "tunnel".to_owned(),
            lease_kind: Some(AssetLeaseKind::Tunnel),
            handle: "socks5://127.0.0.1:9050".to_owned(),
            target: Some("172.18.0.4:80".to_owned()),
            status: AssetStatus::Active,
            pid: None,
            local_listen_addr: None,
            evidence_event_id: None,
            superseded_by: None,
            invalidated_reason: None,
            ledger_version: 0,
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();

    // Round 2 resume: containers SWAP IPs (.2 <-> .4)!
    let summary = FrontierDriver::prepare_resume(
        &bb,
        &[
            ObservedServiceEndpoint {
                endpoint: "172.18.0.4:80".to_owned(),
                fingerprint: ServiceFingerprint {
                    open_ports: BTreeSet::from([80]),
                    banner_or_title_sig: Some("alpha web portal".to_owned()),
                },
            },
            ObservedServiceEndpoint {
                endpoint: "172.18.0.2:80".to_owned(),
                fingerprint: ServiceFingerprint {
                    open_ports: BTreeSet::from([80, 8443]),
                    banner_or_title_sig: Some("beta api gateway".to_owned()),
                },
            },
        ],
        &author,
    )
    .await
    .unwrap();

    assert_eq!(summary.recovered_in_progress, 1);
    assert_eq!(summary.stale_leases_invalidated, 1);
    assert_eq!(summary.services_rebound.len(), 2);
    assert!(
        load_active_assets(&bb).await.unwrap().is_empty(),
        "prior-round ephemeral tunnel lease must be marked Stale on resume"
    );

    let svcs = load_service_identities(&bb).await.unwrap();
    let svc_web = svcs.iter().find(|s| s.service_id == "svc-web").unwrap();
    let svc_api = svcs.iter().find(|s| s.service_id == "svc-api").unwrap();
    assert_eq!(svc_web.current_endpoint, "172.18.0.4:80");
    assert_eq!(svc_api.current_endpoint, "172.18.0.2:80");

    assert!(
        FrontierMatrix::get_cell(&bb, "GET http://172.18.0.4:80/web-admin", "access_state")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        FrontierMatrix::get_cell(&bb, "POST http://172.18.0.2:80/api/v1/token", "auth_session")
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(FrontierMatrix::load_all(&bb).await.unwrap().len(), 2);

    let evs = load_active_evidence(&bb).await.unwrap();
    let ev_web = evs.iter().find(|e| e.key == "prim/web_cookie").unwrap();
    let ev_api = evs.iter().find(|e| e.key == "prim/api_header").unwrap();
    assert_eq!(
        ev_web.target_surface.as_deref(),
        Some("GET http://172.18.0.4:80/web-admin")
    );
    assert_eq!(ev_web.target_host.as_deref(), Some("172.18.0.4:80"));
    assert_eq!(
        ev_api.target_surface.as_deref(),
        Some("POST http://172.18.0.2:80/api/v1/token")
    );
    assert_eq!(ev_api.target_host.as_deref(), Some("172.18.0.2:80"));

    let invs = load_protocol_invariants(&bb).await.unwrap();
    let web_inv = invs.iter().find(|i| i.key == "web_rule").unwrap();
    let api_inv = invs.iter().find(|i| i.key == "api_rule").unwrap();
    assert_eq!(web_inv.scope, InvariantScope::ServiceHost("172.18.0.4:80".to_owned()));
    assert!(web_inv.rule.contains("172.18.0.4:80"));
    assert_eq!(api_inv.scope, InvariantScope::ServiceHost("172.18.0.2:80".to_owned()));
    assert!(api_inv.rule.contains("172.18.0.2:80"));
}

#[tokio::test]
async fn t6_local_carrier_bundles_three_aspects_into_single_focus_slot_with_zero_cold_duplication()
{
    struct BundledFocusInspectLlm {
        active: AtomicUsize,
        peak: AtomicUsize,
        worker_calls: AtomicUsize,
        recorded: std::sync::Mutex<Vec<(Option<qioqio_core::ReasoningEffort>, String)>>,
    }

    #[async_trait]
    impl LlmProvider for BundledFocusInspectLlm {
        fn provider_id(&self) -> &str {
            "bundled-focus-inspect"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let prompt = request
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if prompt.contains("<frontier_synthesizer_slice>") {
                return Ok(LlmResponse {
                    content: r#"{"new_slices":[],"goal_complete":true,"final_summary":"done"}"#
                        .to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    model: request.model,
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                });
            }
            let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(cur, Ordering::SeqCst);
            self.worker_calls.fetch_add(1, Ordering::SeqCst);
            self.recorded
                .lock()
                .unwrap()
                .push((request.reasoning_effort, prompt));
            tokio::time::sleep(Duration::from_millis(25)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(LlmResponse {
                content: r#"{"outcome":"verified","disposition":"target_evaluated","scope":"bundled_full_pass","new_facts":[{"key":"sample/verified","kind":"verified_fact","value":{"ok":true}}],"summary":"verified all bundled aspects"}"#.to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 100,
                    output_tokens: 40,
                    cached_tokens: 80,
                    ..TokenUsage::default()
                },
                model: request.model,
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let tmp = PoolTempDir::new("local-bundle");
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let (_, _, ctx) = make_ctx(tmp.path(), Arc::clone(&bb), Arc::clone(&log));
    let author = AgentId::from_string("seed");

    ingest_frontier_records(
        bb.as_ref(),
        &[FrontierSinkRecord {
            uri: "artifacts/core_module.bin".to_owned(),
            dims: vec![
                "structure_and_surface".to_owned(),
                "computation_and_transform".to_owned(),
                "runtime_and_trace".to_owned(),
            ],
            trust: FrontierTrust::Confirmed,
            priority: None,
            priority_tier: None,
            linked_evidence_ids: Vec::new(),
            meta: None,
        }],
        &[],
        None,
        &author,
    )
    .await
    .unwrap();

    let raw_llm = Arc::new(BundledFocusInspectLlm {
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
        worker_calls: AtomicUsize::new(0),
        recorded: std::sync::Mutex::new(Vec::new()),
    });
    let prefix_guard = Arc::new(PrefixStabilityGuard::new(
        Arc::clone(&raw_llm) as Arc<dyn LlmProvider>
    ));
    let tool_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let m14 = Arc::new(FrontierLedgerPlugin::new(
        FrontierLedgerConfig::default(),
        Arc::clone(&bb),
    ));

    let pump = FrontierPump::new(
        MultiAgentOrchestratorConfig {
            default_model: "worker".to_owned(),
            default_static_prefix: "FROZEN_PREFIX".to_owned(),
            ..MultiAgentOrchestratorConfig::default()
        },
        FrontierPumpConfig {
            default_concurrency: 3,
            default_max_steps_per_probe: 4,
            ..FrontierPumpConfig::default()
        },
        Arc::new(ExecutorRegistry::new()),
        OrchestratorRuntimeOptions::default()
            .with_max_concurrent_workers(3)
            .with_frontier_ledger(Arc::clone(&m14))
            .with_native_runtime(NativeSubagentRuntime::new(
                Arc::clone(&prefix_guard) as Arc<dyn LlmProvider>,
                Arc::clone(&tool_reg),
            )),
    );
    let cfg = FrontierDriverConfig {
        concurrency: 3,
        max_steps_per_probe: 4,
        max_waves: 4,
        static_system_prefix: "FROZEN_PREFIX".to_owned(),
        async_synthesizer: false,
        ..FrontierDriverConfig::default()
    };
    let driver = FrontierDriver::new(
        cfg,
        pump,
        Arc::clone(&prefix_guard) as Arc<dyn LlmProvider>,
        tool_reg,
        Some(m14),
    );
    let _ = driver
        .run_with_telemetry("Inspect artifacts/core_module.bin", &ctx)
        .await
        .unwrap();

    assert_eq!(raw_llm.peak.load(Ordering::SeqCst), 1, "single local carrier must never fan out to K=3 cold workers");
    assert_eq!(raw_llm.worker_calls.load(Ordering::SeqCst), 1, "all 3 aspects must bundle into 1 Focus worker");
    assert_eq!(prefix_guard.epoch(), 0, "PrefixStabilityGuard must see zero drift");

    {
        let recorded = raw_llm.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].0,
            Some(qioqio_core::ReasoningEffort::Medium),
            "bundled local carrier must start in Focus gear"
        );
        assert!(
            recorded[0]
                .1
                .contains("bundled_aspects: structure_and_surface, computation_and_transform, runtime_and_trace"),
            "rendered slice must list all bundled aspects; got: {}",
            recorded[0].1
        );
    }

    let cells = FrontierMatrix::load_all(bb.as_ref()).await.unwrap();
    assert_eq!(cells.len(), 3);
    assert!(
        cells
            .iter()
            .all(|c| matches!(c.state, FrontierCellState::Verified { .. })),
        "all 3 bundled cells must settle cleanly out of InProgress: {cells:?}"
    );
}
