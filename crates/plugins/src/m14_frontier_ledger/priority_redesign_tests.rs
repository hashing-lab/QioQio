//! Property and regression tests for the M14 multi-factor priority & diversity wave scheduling
//! redesign (bounded decomposition, revocable prerequisite leases, breakthrough momentum,
//! prefix diversity, alias deduplication, and non-destructive `ReprioritizeCells` curation).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Mutex as StdMutex;

use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore,
    InMemoryBlackboardStore,
};
use serde_json::json;

use crate::m13_output_compressor::{DiscoveredSurface, SurfaceSourceKind, upsert_discovered_surfaces};
use crate::m14_frontier_ledger::artifacts::{ArtifactCommitRequest, ArtifactKind, commit_artifact};
use crate::m14_frontier_ledger::aspect_exhaustion::{
    ORTHOGONAL_ASPECT_BOOST_BONUS, ORTHOGONAL_ASPECT_BOOST_TTL,
    evaluate_aspect_exhaustion_for_cell,
};
use crate::m14_frontier_ledger::curation::{
    CurationKind, MergeCellSpec, ReprioritizeCellSpec, merge_frontier_cells_versioned,
    reprioritize_frontier_cells_versioned,
};
use crate::m14_frontier_ledger::dimensions::{
    AnalysisAspect, WaitCondition, bump_ledger_version, canonicalize_surface_key_structural,
    current_ledger_version, select_host_fair_top_k,
};
use crate::m14_frontier_ledger::governance::{AssetLeaseRecord, AssetStatus, register_asset_lease};
use crate::m14_frontier_ledger::lease_host::AssetLeaseKind;
use crate::m14_frontier_ledger::ledger::{
    EvidenceKind, EvidenceWriteInput, ReopenScope, record_evidence,
};
use crate::m14_frontier_ledger::matrix::{
    DECOY_FLOOR, DEFAULT_PRIORITY, FrontierCell, FrontierCellState, FrontierCellUpdate,
    FrontierMatrix, FrontierTrust, FrontierUpdateKind, INFERRED_PRIORITY, frontier_cell_key,
};
use crate::m14_frontier_ledger::policy::{
    BoostReason, DispatchTier, FrontierScoringContext, MAX_EFFECTIVE_PRIORITY, PriorityBoostLease,
    PriorityTier, ProbeDisposition, QUEUE_SNAPSHOT_KEY, QueuePrioritySnapshot,
    compute_effective_priority, compute_priority_breakdown_with_context, dispatch_tier_with_context,
    normalize_surface_identity,
};
use crate::m14_frontier_ledger::provenance::{
    EventSliceRef, INVOCATION_KEY_PREFIX, PriorInvocationRecord,
};
use crate::m14_frontier_ledger::scheduler::{
    claim_next_pool_cell_with_carriers, unlock_waiting_cells_on_lease,
};
use crate::m14_frontier_ledger::sink::{
    FrontierSinkRecord, SinkIngestContext, ingest_frontier_sink_delta_extended,
};

struct TempTestDir(std::path::PathBuf);

impl TempTestDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "qioqio-m14-prio-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn test_1_breakthrough_linked_surface_beats_stale_boosted_cells_and_writes_queue_snapshot() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-a18");

    // Seed older historical surfaces: /index.php (with 1 covered sibling -> D_stem=0.741)
    // and /keys (state_and_identity waiting on AuthRequired + dataflow_and_input sibling).
    FrontierMatrix::upsert_canonical_cell(
        &store,
        "GET http://10.0.0.1/index.php",
        "structure_and_surface",
        DEFAULT_PRIORITY,
        FrontierTrust::Confirmed,
        Some("ev-0"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::record_cell_result(
        &store,
        None,
        FrontierCellUpdate::new(
            "GET http://10.0.0.1/index.php",
            "structure_and_surface",
            FrontierUpdateKind::ScopedTried,
            "ev-1",
            author.clone(),
        )
        .with_scope("baseline"),
        3,
    )
    .await
    .unwrap();
    FrontierMatrix::upsert_canonical_cell(
        &store,
        "GET http://10.0.0.1/index.php",
        "dataflow_and_input",
        1.30, // simulate legacy inflated base_priority
        FrontierTrust::Confirmed,
        Some("ev-2"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();

    FrontierMatrix::upsert_canonical_cell(
        &store,
        "GET http://10.0.0.1/keys",
        "state_and_identity",
        DEFAULT_PRIORITY,
        FrontierTrust::Confirmed,
        Some("ev-3"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::upsert_canonical_cell(
        &store,
        "GET http://10.0.0.1/keys",
        "dataflow_and_input",
        DEFAULT_PRIORITY,
        FrontierTrust::Confirmed,
        Some("ev-4"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();

    // /keys returns AuthRequired -> parks as AwaitingHigherPrivilege, grants UnblockPrivilege lease
    // to /index.php (dataflow_and_input) but NOT to /keys (dataflow_and_input).
    FrontierMatrix::record_cell_result(
        &store,
        None,
        FrontierCellUpdate::new(
            "GET http://10.0.0.1/keys",
            "state_and_identity",
            FrontierUpdateKind::ScopedTried,
            "ev-403",
            author.clone(),
        )
        .with_disposition(ProbeDisposition::AuthRequired),
        3,
    )
    .await
    .unwrap();

    // Breakthrough: cross-surface InterestingPrimitive unlocks /keys & reclaims old leases.
    let ev_out = record_evidence(
        &store,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::InterestingPrimitive,
            key: "breakthrough/control_access".to_owned(),
            target_surface: Some("GET http://10.0.0.1/keys".to_owned()),
            value: json!({"token": "privileged"}),
            evidence_event_id: "ev-breakthrough".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::CrossSurface,
            author: author.clone(),
        },
    )
    .await
    .unwrap();

    // Synthesizer emits the newly unlocked downstream target with High tier & linked breakthrough evidence.
    FrontierMatrix::upsert_canonical_cell_with_tier(
        &store,
        "POST http://10.0.0.1/control.php?run_code",
        "dataflow_and_input",
        PriorityTier::High.base_score(),
        Some(PriorityTier::High),
        FrontierTrust::Confirmed,
        Some("ev-synth"),
        None,
        std::slice::from_ref(&ev_out.record.id),
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();

    let version_before_peek = current_ledger_version(&store).await.unwrap();
    let (_, ranked) = FrontierMatrix::peek_ranked_queue(&store).await.unwrap();
    let version_after_peek = current_ledger_version(&store).await.unwrap();

    assert_eq!(
        version_before_peek, version_after_peek,
        "peek_ranked_queue must write queue_snapshot WITHOUT incrementing ledger_version"
    );
    assert_eq!(
        ranked[0].1.surface_key,
        "POST http://10.0.0.1/control.php?run_code",
        "breakthrough-linked downstream cell must jump to #1 ahead of historical cells"
    );
    let top_bd = ranked[0]
        .1
        .last_priority_breakdown
        .as_ref()
        .expect("ranked cell must carry breakdown");
    assert_eq!(top_bd.dispatch_tier, DispatchTier::BreakthroughOrReopen.as_u8());
    assert!(
        (top_bd.effective_priority - 1.642).abs() < 0.01,
        "expected ~1.642 (1.15 + 0.216 + 0.200 + 0.076), got {:.4} ({top_bd:?})",
        top_bd.effective_priority
    );

    // Verify exact shared JSON snapshot contract at `frontier/meta/queue_snapshot`.
    let snap_entry = store
        .read(QUEUE_SNAPSHOT_KEY)
        .await
        .unwrap()
        .expect("queue_snapshot must be persisted");
    let snap: QueuePrioritySnapshot = serde_json::from_value(snap_entry.value).unwrap();
    assert_eq!(snap.ledger_version, version_after_peek);
    assert!(snap.breakthrough_version >= ev_out.record.ledger_version);
    let top_snap = snap
        .cells
        .get(&ranked[0].1.cell_key)
        .expect("snapshot must key cells by cell.cell_key");
    assert!((top_snap.effective_priority - top_bd.effective_priority).abs() < 1e-9);
    assert!((top_snap.intrinsic_base - 1.15).abs() < 1e-9);
    assert!((top_snap.evidence_bonus - 0.21617).abs() < 0.002);
    assert!((top_snap.breakthrough_momentum - 0.20).abs() < 0.01);
    assert!((top_snap.structural_spec - 0.076).abs() < 1e-6);
}

#[tokio::test]
async fn test_2_revocable_privilege_lease_excludes_consumers_differentiates_aspects_and_reclaims() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-priv");

    // Target restricted surface + its sibling aspect (consumer stem).
    for (surf, dim) in [
        ("GET http://10.0.0.2:8080/keys", "state_and_identity"),
        ("GET http://10.0.0.2:8080/keys", "dataflow_and_input"),
        ("POST http://10.0.0.2:8080/login", "state_and_identity"),
        ("GET http://10.0.0.2:8080/proxy", "dependency_and_pivot"),
        ("GET http://10.0.0.2:8080/search", "dataflow_and_input"),
    ] {
        FrontierMatrix::upsert_canonical_cell(
            &store,
            surf,
            dim,
            DEFAULT_PRIORITY,
            FrontierTrust::Confirmed,
            Some("ev-seed"),
            None,
            &[],
            WaitCondition::None,
            &author,
        )
        .await
        .unwrap();
    }

    // Trigger AuthRequired on /keys (state_and_identity).
    FrontierMatrix::record_cell_result(
        &store,
        None,
        FrontierCellUpdate::new(
            "GET http://10.0.0.2:8080/keys",
            "state_and_identity",
            FrontierUpdateKind::ScopedTried,
            "ev-403",
            author.clone(),
        )
        .with_disposition(ProbeDisposition::AuthRequired),
        3,
    )
    .await
    .unwrap();

    let keys_df = FrontierMatrix::get_cell(&store, "GET http://10.0.0.2:8080/keys", "dataflow_and_input")
        .await
        .unwrap()
        .unwrap();
    assert!(
        keys_df.active_boosts.is_empty(),
        "privilege-blocked consumer stem must NEVER receive UnblockPrivilege lease"
    );

    let login = FrontierMatrix::get_cell(&store, "POST http://10.0.0.2:8080/login", "state_and_identity")
        .await
        .unwrap()
        .unwrap();
    let proxy = FrontierMatrix::get_cell(&store, "GET http://10.0.0.2:8080/proxy", "dependency_and_pivot")
        .await
        .unwrap()
        .unwrap();
    let search = FrontierMatrix::get_cell(&store, "GET http://10.0.0.2:8080/search", "dataflow_and_input")
        .await
        .unwrap()
        .unwrap();

    assert_eq!(login.base_priority, DEFAULT_PRIORITY);
    assert_eq!(proxy.base_priority, DEFAULT_PRIORITY);
    assert_eq!(search.base_priority, DEFAULT_PRIORITY);
    assert!((login.active_boosts[0].bonus - 0.25).abs() < 1e-9);
    assert!((proxy.active_boosts[0].bonus - 0.15).abs() < 1e-9);
    assert!((search.active_boosts[0].bonus - 0.08).abs() < 1e-9);

    // Check TTL expiry behavior in scoring context before unlock.
    let all_cells = FrontierMatrix::load_all(&store).await.unwrap();
    let expired_ctx = FrontierScoringContext::build(
        &all_cells,
        &[],
        &[],
        &BTreeMap::new(),
        login.active_boosts[0].granted_at_version + login.active_boosts[0].ttl_versions + 1,
    );
    assert_eq!(
        compute_priority_breakdown_with_context(&login, &expired_ctx).prereq_lease_bonus,
        0.0,
        "expired lease must contribute 0.0"
    );

    // Registering a live session credential lease unlocks /keys and immediately reclaims leases.
    let cred_lease = register_asset_lease(
        &store,
        AssetLeaseRecord {
            id: "sess-admin".to_owned(),
            kind: "session_credential".to_owned(),
            lease_kind: Some(AssetLeaseKind::SessionCredential),
            handle: "cookie=admin".to_owned(),
            target: Some("10.0.0.2:8080".to_owned()),
            status: AssetStatus::Active,
            pid: None,
            local_listen_addr: None,
            evidence_event_id: Some("ev-cred".to_owned()),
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
    assert!(cred_lease.ledger_version > 0, "active lease must record ledger_version for V_break");
    let _ = unlock_waiting_cells_on_lease(&store, &cred_lease, &author).await.unwrap();

    let login_after = FrontierMatrix::get_cell(&store, "POST http://10.0.0.2:8080/login", "state_and_identity")
        .await
        .unwrap()
        .unwrap();
    let proxy_after = FrontierMatrix::get_cell(&store, "GET http://10.0.0.2:8080/proxy", "dependency_and_pivot")
        .await
        .unwrap()
        .unwrap();
    assert!(
        login_after.active_boosts.is_empty() && proxy_after.active_boosts.is_empty(),
        "unlock_waiting_cells_on_lease must immediately reclaim all UnblockPrivilege leases"
    );
}

#[tokio::test]
async fn test_3_aspect_exhaustion_grants_short_lived_lease_without_permanent_base_inflation() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-exh");

    // Seed an old module and a fresh high-value module.
    let (old_cell, _) = FrontierMatrix::upsert_canonical_cell(
        &store,
        "old_module.bin",
        "computation_and_transform",
        DEFAULT_PRIORITY,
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
    FrontierMatrix::upsert_canonical_cell(
        &store,
        "old_module.bin",
        "runtime_and_trace",
        DEFAULT_PRIORITY,
        FrontierTrust::Confirmed,
        Some("ev-0b"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::upsert_canonical_cell_with_tier(
        &store,
        "new_module.bin",
        "computation_and_transform",
        PriorityTier::High.base_score(),
        Some(PriorityTier::High),
        FrontierTrust::Confirmed,
        Some("ev-1"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();

    // Two zero-gain waves on old_module.bin::computation_and_transform + 8 zero-delta invocations.
    for i in 1..=2 {
        FrontierMatrix::record_cell_result(
            &store,
            None,
            FrontierCellUpdate::new(
                "old_module.bin",
                "computation_and_transform",
                FrontierUpdateKind::ScopedTried,
                format!("ev-miss-{i}"),
                author.clone(),
            )
            .with_scope(format!("scope_{i}")),
            5,
        )
        .await
        .unwrap();
    }
    for i in 0..8 {
        let inv = PriorInvocationRecord {
            surface_key: "old_module.bin".to_owned(),
            tool_name: "bash_pty".to_owned(),
            payload_sha256: format!("sha256-{i:064}"),
            payload_artifact_path: format!("invocations/inv-{i}.sh"),
            exit_code: Some(0),
            is_error: false,
            output_byte_len: 8,
            output_head_slice: EventSliceRef {
                event_id: format!("ev-inv-{i}"),
                byte_len: 8,
                head_excerpt: "no delta".to_owned(),
            },
            yielded_ledger_delta: false,
            recorded_at: Utc::now(),
        };
        store
            .write(BlackboardEntry::new(
                format!("{INVOCATION_KEY_PREFIX}old-mod-{i}"),
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&inv).unwrap(),
                author.clone(),
            ))
            .await
            .unwrap();
    }

    let report = evaluate_aspect_exhaustion_for_cell(&store, &old_cell.cell_key, None, 2, 8, &author)
        .await
        .unwrap()
        .expect("exhaustion must trigger");
    assert!(report.activated_orthogonal_aspects.contains(&AnalysisAspect::RuntimeAndTrace));

    let sib = FrontierMatrix::get_cell(&store, "old_module.bin", "runtime_and_trace")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        sib.base_priority, DEFAULT_PRIORITY,
        "aspect_exhaustion must NOT permanently inflate base_priority to 1.35"
    );
    let lease = sib
        .active_boosts
        .iter()
        .find(|b| b.reason == BoostReason::OrthogonalAspectPivot)
        .expect("sibling must receive OrthogonalAspectPivot lease");
    assert!((lease.bonus - ORTHOGONAL_ASPECT_BOOST_BONUS).abs() < 1e-9);
    assert_eq!(lease.ttl_versions, ORTHOGONAL_ASPECT_BOOST_TTL);

    // Fresh high-value new_module.bin MUST still beat exhausted old_module.bin's sibling!
    let (_, ranked) = FrontierMatrix::peek_ranked_queue(&store).await.unwrap();
    assert_eq!(
        ranked[0].1.surface_key, "new_module.bin",
        "low-yield exhausted carrier pivot must NOT invert fresh High-tier module"
    );

    // After 15 versions, the orthogonal pivot lease expires cleanly to 0.0.
    let all_cells = FrontierMatrix::load_all(&store).await.unwrap();
    let later_ctx = FrontierScoringContext::build(
        &all_cells,
        &[],
        &[],
        &BTreeMap::new(),
        lease.granted_at_version + ORTHOGONAL_ASPECT_BOOST_TTL,
    );
    assert_eq!(
        compute_priority_breakdown_with_context(&sib, &later_ctx).prereq_lease_bonus,
        0.0
    );
}

#[tokio::test]
async fn test_4_bounded_score_invariants_deferred_tier_no_max_ratchet_and_reprioritize_curation() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-bounds");

    // Record several cross-surface primitives to saturate evidence weight.
    let mut ev_ids = Vec::new();
    for i in 0..4 {
        let out = record_evidence(
            &store,
            None,
            false,
            EvidenceWriteInput {
                kind: EvidenceKind::InterestingPrimitive,
                key: format!("prim/cross_{i}"),
                target_surface: Some("POST http://10.0.0.9/a/b/c?x&y".to_owned()),
                value: json!({"i": i}),
                evidence_event_id: format!("ev-p-{i}"),
                spill_path: None,
                supersedes: Vec::new(),
                reopen_scope: ReopenScope::CrossSurface,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
        ev_ids.push(out.record.id);
    }

    let (mut extreme, _) = FrontierMatrix::upsert_canonical_cell_with_tier(
        &store,
        "POST http://10.0.0.9/a/b/c?x=1&y=2",
        "state_and_identity",
        PriorityTier::Critical.base_score(),
        Some(PriorityTier::Critical),
        FrontierTrust::Confirmed,
        Some("ev-crit"),
        None,
        &ev_ids,
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();
    extreme.state = FrontierCellState::ReopenCandidate {
        reason: "saturated".to_owned(),
        prior_scopes: BTreeSet::new(),
    };
    extreme.active_boosts.push(PriorityBoostLease {
        reason: BoostReason::UnblockPrivilege,
        granted_for_key: None,
        target_host: Some("10.0.0.9".to_owned()),
        bonus: 0.99, // even oversized raw bonus must clamp to 0.25
        granted_at_version: extreme.ledger_version,
        ttl_versions: 60,
    });
    let evs = crate::m14_frontier_ledger::load_active_evidence(&store).await.unwrap();
    let mut ctx = FrontierScoringContext::build(&[extreme.clone()], &evs, &[], &BTreeMap::new(), extreme.ledger_version);
    ctx.active_waiting_privilege_hosts.insert("10.0.0.9".to_owned());
    let bd = compute_priority_breakdown_with_context(&extreme, &ctx);
    assert!(
        bd.effective_priority <= MAX_EFFECTIVE_PRIORITY,
        "effective priority must stay strictly bounded <= {MAX_EFFECTIVE_PRIORITY}, got {}",
        bd.effective_priority
    );
    assert!(
        bd.effective_priority < 2.35,
        "effective priority raw sum must stay < 2.35, got {}",
        bd.effective_priority
    );
    assert!(bd.prereq_lease_bonus <= 0.25 + 1e-9);

    // Trust bounds: Inferred <= 0.70, IsolatedNoise <= 0.05.
    let (inferred, _) = FrontierMatrix::upsert_cell_with_tier(
        &store,
        "GET http://10.0.0.9/guess",
        "state_and_identity",
        1.40,
        Some(PriorityTier::Critical),
        FrontierTrust::Inferred,
        None,
        None,
        &author,
    )
    .await
    .unwrap();
    assert!(compute_effective_priority(&inferred, &BTreeMap::new()) <= INFERRED_PRIORITY + 1e-9);

    let (noise, _) = FrontierMatrix::upsert_cell_with_trust(
        &store,
        "GET http://10.0.0.9/decoy",
        "state_and_identity",
        1.40,
        FrontierTrust::IsolatedNoise,
        None,
        None,
        &author,
    )
    .await
    .unwrap();
    assert!(compute_effective_priority(&noise, &BTreeMap::new()) <= DECOY_FLOOR + 1e-9);

    // Passive re-upsert must NOT max-ratchet base_priority; merge must NOT propagate high base_priority.
    let (target_c, _) = FrontierMatrix::upsert_cell_with_trust(
        &store,
        "GET http://10.0.0.9/stable",
        "dataflow_and_input",
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &author,
    )
    .await
    .unwrap();
    let (after_reupsert, created) = FrontierMatrix::upsert_cell_with_trust(
        &store,
        "GET http://10.0.0.9/stable",
        "dataflow_and_input",
        1.40,
        FrontierTrust::Confirmed,
        None,
        None,
        &author,
    )
    .await
    .unwrap();
    assert!(!created);
    assert_eq!(after_reupsert.base_priority, target_c.base_priority);

    // Merge alias with higher base_priority into destination -> dest base_priority stays uninflated.
    FrontierMatrix::upsert_cell_with_trust(
        &store,
        "GET http://10.0.0.9/alias_inflated",
        "dataflow_and_input",
        1.35,
        FrontierTrust::Confirmed,
        None,
        None,
        &author,
    )
    .await
    .unwrap();
    let snap_v = current_ledger_version(&store).await.unwrap();
    let mrep = merge_frontier_cells_versioned(
        &store,
        &[MergeCellSpec {
            from_surface: "GET http://10.0.0.9/alias_inflated".to_owned(),
            into_surface: "GET http://10.0.0.9/stable".to_owned(),
            dimension: Some("dataflow_and_input".to_owned()),
            reason: "alias".to_owned(),
        }],
        snap_v,
        &author,
    )
    .await
    .unwrap();
    assert_eq!(mrep.applied, 1);
    let merged_dest = FrontierMatrix::get_cell(&store, "GET http://10.0.0.9/stable", "dataflow_and_input")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(merged_dest.base_priority, 1.0);

    // Non-destructive ReprioritizeCells -> Deferred demotes to Tier 2 & excludes from high_priority_remaining.
    let v_before_reprio = current_ledger_version(&store).await.unwrap();
    let rrep = reprioritize_frontier_cells_versioned(
        &store,
        &[ReprioritizeCellSpec {
            surface: "GET http://10.0.0.9/stable".to_owned(),
            dimension: Some("dataflow_and_input".to_owned()),
            priority_tier: PriorityTier::Deferred,
            reason: "low yield defer".to_owned(),
            handoff: None,
            origin_consultant: None,
            resolved_origin: None,
        }],
        v_before_reprio,
        &author,
    )
    .await
    .unwrap();
    assert_eq!(rrep.applied, 1);
    assert_eq!(rrep.records[0].kind, CurationKind::ReprioritizeCells);
    let deferred_cell = FrontierMatrix::get_cell(&store, "GET http://10.0.0.9/stable", "dataflow_and_input")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deferred_cell.priority_tier, Some(PriorityTier::Deferred));
    assert!(!deferred_cell.is_high_priority_remaining());
    assert_eq!(
        dispatch_tier_with_context(&deferred_cell, &FrontierScoringContext::empty()),
        DispatchTier::ActiveDifferentialOrDeferred
    );

    // Stale snapshot version must be rejected by optimistic lock!
    let stale_rep = reprioritize_frontier_cells_versioned(
        &store,
        &[ReprioritizeCellSpec {
            surface: "GET http://10.0.0.9/stable".to_owned(),
            dimension: Some("dataflow_and_input".to_owned()),
            priority_tier: PriorityTier::High,
            reason: "stale attempt".to_owned(),
            handoff: None,
            origin_consultant: None,
            resolved_origin: None,
        }],
        v_before_reprio,
        &author,
    )
    .await
    .unwrap();
    assert_eq!(stale_rep.applied, 0);
    assert_eq!(stale_rep.skipped_stale, 1);
}

#[tokio::test]
async fn test_5_wave_diversity_prefix_load_and_fnv1a_eliminates_alphabetical_starvation() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-div");

    // Seed 12 identical-priority cells on ONE host across 3 distinct directory prefixes.
    for prefix in ["/alpha", "/beta", "/gamma"] {
        for idx in 1..=4 {
            FrontierMatrix::upsert_canonical_cell(
                &store,
                &format!("GET http://10.0.0.3{prefix}/item_{idx}"),
                "dataflow_and_input",
                DEFAULT_PRIORITY,
                FrontierTrust::Confirmed,
                Some("ev-seed"),
                None,
                &[],
                WaitCondition::None,
                &author,
            )
            .await
            .unwrap();
        }
    }

    // 1. select_host_fair_top_k(k=3) must pick 3 distinct prefixes rather than 3 /alpha/* items!
    let (_, ranked) = FrontierMatrix::peek_ranked_queue(&store).await.unwrap();
    let picked = select_host_fair_top_k(ranked, 3, false, &HashMap::new());
    let picked_prefixes: BTreeSet<&str> = picked.iter().map(|c| c.path_prefix.as_str()).collect();
    assert_eq!(
        picked_prefixes.len(),
        3,
        "k=3 wave batch on 1 host must spread across all 3 directory prefixes, got {picked_prefixes:?}"
    );

    // 2. claim_next_pool_cell_with_carriers across 3 concurrent slots must also spread across all 3 prefixes!
    let locked = HashSet::new();
    let mut host_counts = HashMap::new();
    let mut carrier_counts = HashMap::new();
    let mut in_flight_surfaces = HashSet::new();
    let mut claimed_prefixes = BTreeSet::new();
    for _ in 0..3 {
        let claimed = claim_next_pool_cell_with_carriers(
            &store,
            &author,
            false,
            &locked,
            &host_counts,
            &carrier_counts,
            &in_flight_surfaces,
            false,
        )
        .await
        .unwrap()
        .expect("must claim cell");
        claimed_prefixes.insert(claimed.cell.path_prefix.clone());
        *host_counts.entry(claimed.host_key).or_insert(0) += 1;
        *carrier_counts.entry(claimed.carrier_key).or_insert(0) += 1;
        in_flight_surfaces.insert(claimed.canonical_surface);
    }
    assert_eq!(
        claimed_prefixes.len(),
        3,
        "3 concurrent pool slots must fan out across all 3 directory prefixes, got {claimed_prefixes:?}"
    );

    // 3. Zero-gain prefix saturation damps /alpha when /alpha accumulates zero-gain misses.
    for idx in 1..=3 {
        FrontierMatrix::record_cell_result(
            &store,
            None,
            FrontierCellUpdate::new(
                format!("GET http://10.0.0.3/alpha/item_{idx}"),
                "dataflow_and_input",
                FrontierUpdateKind::ScopedTried,
                format!("ev-zg-{idx}"),
                author.clone(),
            )
            .with_scope("probe1"),
            5,
        )
        .await
        .unwrap();
    }
    let all = FrontierMatrix::load_all(&store).await.unwrap();
    let ctx = FrontierScoringContext::build(&all, &[], &[], &BTreeMap::new(), 100);
    let alpha_rem = all
        .iter()
        .find(|c| c.surface_key == "GET http://10.0.0.3/alpha/item_4")
        .unwrap();
    let gamma_rem = all
        .iter()
        .find(|c| c.surface_key == "GET http://10.0.0.3/gamma/item_4")
        .unwrap();
    let bd_alpha = compute_priority_breakdown_with_context(alpha_rem, &ctx);
    let bd_gamma = compute_priority_breakdown_with_context(gamma_rem, &ctx);
    assert!(
        bd_alpha.stem_saturation < bd_gamma.stem_saturation
            && bd_alpha.effective_priority < bd_gamma.effective_priority,
        "zero-gain prefix /alpha must damp below untouched /gamma: alpha={bd_alpha:?} gamma={bd_gamma:?}"
    );
}

#[tokio::test]
async fn test_6_surface_dedup_default_ports_relative_routes_bare_tokens_and_html_anchor_tier() {
    // 1. RFC-3986 default port stripping (:80 for http, :443 for https), preserving non-default ports.
    assert_eq!(
        canonicalize_surface_key_structural("POST http://10.0.0.5:80/control.php?run_code=1"),
        canonicalize_surface_key_structural("POST http://10.0.0.5/control.php?run_code=2")
    );
    assert_eq!(
        canonicalize_surface_key_structural("GET https://10.0.0.5:443/api"),
        "GET https://10.0.0.5/api"
    );
    assert_eq!(
        canonicalize_surface_key_structural("GET http://10.0.0.5:8080/api"),
        "GET http://10.0.0.5:8080/api"
    );
    assert_eq!(
        normalize_surface_identity("http://10.0.0.5:80/control.php"),
        normalize_surface_identity("http://10.0.0.5/control.php")
    );

    // 2. Sink ingestion under a single remote host normalizes relative routes, drops bare param
    //    tokens, folds bare remote filenames, preserves committed ArtifactRecords, and auto-links
    //    same-batch evidence IDs!
    let tmp = TempTestDir::new("sink-dedup");
    let art_dir = tmp.path().join("artifacts");
    let bin_path = tmp.path().join("validator.dat");
    std::fs::write(&bin_path, b"binary-payload-v1").unwrap();

    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-sink");
    commit_artifact(
        &store,
        None,
        &art_dir,
        ArtifactCommitRequest {
            kind: ArtifactKind::BinarySample,
            source_path: bin_path,
            target_host: Some("10.0.0.5:80".to_owned()),
            label: Some("validator.dat".to_owned()),
            evidence_event_id: "ev-art".to_owned(),
            tool_exit_code: Some(0),
            supersedes: None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();

    let sink_file = tmp.path().join("sink.jsonl");
    let lines = [
        json!({
            "record_kind": "evidence",
            "key": "prim/batch_find",
            "kind": "interesting_primitive",
            "reopen_scope": "cross_surface",
            "value": {"ok": true}
        }),
        json!({
            "record_kind": "surface",
            "uri": "POST /control.php?run_code=abc",
            "dims": ["dataflow_and_input"],
            "trust": "confirmed",
            "priority_tier": "high"
        }),
        json!({
            "record_kind": "surface",
            "uri": "control.php",
            "dims": ["dataflow_and_input"],
            "trust": "confirmed"
        }),
        json!({
            "record_kind": "surface",
            "uri": "run_code",
            "dims": ["dataflow_and_input"],
            "trust": "confirmed"
        }),
        json!({
            "record_kind": "surface",
            "uri": "validator.dat",
            "dims": ["computation_and_transform"],
            "trust": "confirmed"
        }),
    ];
    std::fs::write(
        &sink_file,
        lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();

    let cursors = StdMutex::new(HashMap::new());
    let rep = ingest_frontier_sink_delta_extended(
        &store,
        &sink_file,
        &cursors,
        &["dataflow_and_input"],
        Some("ev-step"),
        &author,
        SinkIngestContext {
            artifacts_dir: Some(&art_dir),
            work_dir: Some(tmp.path()),
            default_target_host: Some("10.0.0.5:80"),
            ..SinkIngestContext::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(rep.evidence_recorded, 1);

    let cells = FrontierMatrix::load_all(&store).await.unwrap();
    let surfaces: Vec<&str> = cells.iter().map(|c| c.surface_key.as_str()).collect();
    assert!(
        surfaces.contains(&"POST http://10.0.0.5/control.php?run_code"),
        "relative route must normalize to single remote origin without :80, got {surfaces:?}"
    );
    assert!(
        surfaces.contains(&"http://10.0.0.5/control.php"),
        "bare remote filename must rewrite to full remote URL, got {surfaces:?}"
    );
    assert!(
        !surfaces.contains(&"run_code"),
        "bare query-param token must NEVER create a phantom LocalArtifact cell, got {surfaces:?}"
    );
    assert!(
        surfaces.contains(&"validator.dat"),
        "real committed ArtifactRecord must be preserved verbatim, got {surfaces:?}"
    );
    let ctrl_cell = cells
        .iter()
        .find(|c| c.surface_key == "POST http://10.0.0.5/control.php?run_code")
        .unwrap();
    assert_eq!(ctrl_cell.priority_tier, Some(PriorityTier::High));
    assert!(
        !ctrl_cell.linked_evidence_ids.is_empty(),
        "same-batch evidence ID must auto-link to newly created surface cell"
    );

    // 3. HTML AnchorHref defaults to Inferred / PriorityTier::Low via upsert_canonical_cell.
    let html_store = InMemoryBlackboardStore::new();
    let discovered = vec![
        DiscoveredSurface {
            surface_key: "GET http://10.0.0.5:80/nav".to_owned(),
            raw_path: "/nav".to_owned(),
            dimensions: vec!["auth:unauth".to_owned(), "auth:role_a".to_owned()],
            is_decoy_candidate: false,
            source_kind: SurfaceSourceKind::AnchorHref,
        },
        DiscoveredSurface {
            surface_key: "POST http://10.0.0.5:80/submit".to_owned(),
            raw_path: "/submit".to_owned(),
            dimensions: vec!["input".to_owned()],
            is_decoy_candidate: false,
            source_kind: SurfaceSourceKind::FormAction,
        },
    ];
    upsert_discovered_surfaces(&html_store, &discovered, &author)
        .await
        .unwrap();
    let html_cells = FrontierMatrix::load_all(&html_store).await.unwrap();
    assert_eq!(
        html_cells.len(),
        2,
        "AnchorHref duplicate auth:* dims must converge into 1 canonical state_and_identity cell"
    );
    let nav = html_cells
        .iter()
        .find(|c| c.surface_key == "GET http://10.0.0.5/nav")
        .expect("nav cell must strip :80");
    assert_eq!(nav.trust, FrontierTrust::Inferred);
    assert_eq!(nav.priority_tier, Some(PriorityTier::Low));
    assert!(compute_effective_priority(nav, &BTreeMap::new()) <= INFERRED_PRIORITY + 1e-9);
    let form = html_cells
        .iter()
        .find(|c| c.surface_key == "POST http://10.0.0.5/submit")
        .expect("form cell must strip :80");
    assert_eq!(form.trust, FrontierTrust::Confirmed);
    assert_eq!(form.priority_tier, Some(PriorityTier::Normal));

    // Suppress unused helper warning if FrontierSinkRecord / frontier_cell_key / bump_ledger_version not directly called.
    let _ = (
        FrontierSinkRecord::default(),
        frontier_cell_key("a", "b"),
        bump_ledger_version(&html_store, &author).await.unwrap(),
        std::mem::size_of::<FrontierCell>(),
    );
}

#[test]
fn test_8_breakthrough_focus_continuation_extends_resets_yield_and_still_yields_on_zero_variance() {
    use std::sync::Arc;
    use crate::m11_multi_agent_orchestrator::{
        FocusEscalationConfig, ProbeProgressTracker, SlotGear, SlotGearController,
        StepBudgetDecision, ToolStepObservation,
    };
    use crate::m14_frontier_ledger::sink::FrontierSinkReport;

    // 1. Verify typed breakthrough detection on FrontierSinkReport.
    let base_rep = FrontierSinkReport {
        cells_created: 2,
        evidence_recorded: 1,
        primitives_recorded: 1,
        ..FrontierSinkReport::default()
    };
    assert_eq!(
        base_rep.breakthrough_signals(),
        0,
        "non-cross-surface primitive / plain surface must not count as breakthrough"
    );
    let bt_rep = FrontierSinkReport {
        verified_scripts_committed: 1,
        cross_surface_primitives_recorded: 1,
        deliverables_recorded: 1,
        leases_registered: 1,
        ..FrontierSinkReport::default()
    };
    assert_eq!(bt_rep.breakthrough_signals(), 4);

    // 2. Slot starts in Competitive Probe gear with tight deadlock cap and zero_variance_yield_steps.
    let progress = Arc::new(ProbeProgressTracker::new());
    let cfg = FocusEscalationConfig {
        focus_max_steps: 20,
        focus_wall_secs: 150,
        uncontested_focus_wall_secs: 150,
        competitive_yield_steps: Some(4),
        zero_variance_yield_steps: Some(3),
        focus_min_grace_steps: 2,
        deadlock_safety_cap_secs: 300,
        breakthrough_extension_steps: 25,
        breakthrough_extension_secs: 180,
        ..FocusEscalationConfig::default()
    };
    let ctrl = SlotGearController::new(
        SlotGear::Probe,
        6,
        60,
        4,
        60,
        2,
        cfg,
        Arc::clone(&progress),
        None,
    );
    ctrl.set_active_carriers(2); // Competitive mode

    // Accumulate 3 distinct non-delta steps (approaching competitive_yield_steps = 4).
    for step in 1..=3 {
        ctrl.record_tool_activity(ToolStepObservation::from_call_and_output(
            step,
            "exec_cmd",
            &json!({"n": step}),
            Some(0),
            false,
            &format!("out-{step}-{}", "x".repeat(step * 10)),
            false,
        ));
    }
    assert_eq!(ctrl.activity_snapshot().distinct_since_delta, 3);
    assert_eq!(ctrl.gear(), SlotGear::Probe);

    // Record a verified breakthrough signal -> escalates to Focus, resets competitive_yield_steps,
    // grants +25 steps (20 + 25 = 45) and +180s wall capped strictly at deadlock_safety_cap_secs (300).
    progress.record_gains(1, 0);
    progress.record_breakthrough(1);
    let bt = ctrl
        .apply_breakthrough_if_observed(4)
        .expect("breakthrough must trigger continuation");
    assert_eq!(bt.previous_gear, SlotGear::Probe);
    assert_eq!(bt.new_gear, SlotGear::Focus);
    assert_eq!(ctrl.gear(), SlotGear::Focus);
    assert_eq!(ctrl.activity_snapshot().distinct_since_delta, 0);
    assert_eq!(ctrl.current_step_budget(), 45);
    assert_eq!(ctrl.current_wall_budget_secs(), 300);
    assert_eq!(ctrl.breakthrough_extensions_granted(), 1);
    assert_eq!(ctrl.evaluate_step_boundary(5), StepBudgetDecision::Continue);

    // 3. Afterward, hitting zero_variance_yield_steps (3 identical structure buckets) MUST yield cleanly!
    for step in 6..=8 {
        ctrl.record_tool_activity(ToolStepObservation::from_call_and_output(
            step,
            "exec_cmd",
            &json!({"probe": step}),
            Some(1),
            true,
            &format!("same-len-err-{step}"),
            false,
        ));
    }
    assert_eq!(
        ctrl.evaluate_step_boundary(8),
        StepBudgetDecision::EnterWrapUp,
        "post-breakthrough Focus slot must still yield cleanly on zero_variance_yield_steps"
    );
}

#[test]
fn test_9_expired_asset_lease_renders_refresh_label_and_is_excluded_from_scoring_context() {
    use chrono::Duration as ChronoDuration;
    use crate::m11_multi_agent_orchestrator::{
        SliceProjectionConfig, SliceProjectionInput, render_probe_slice_structured,
    };
    use crate::m14_frontier_ledger::policy::FrontierWavePhase;

    let now = Utc::now();
    let expired_with_script = AssetLeaseRecord {
        id: "sess-expired-refreshable".to_owned(),
        kind: "session_credential".to_owned(),
        lease_kind: Some(AssetLeaseKind::SessionCredential),
        handle: "tok=old123".to_owned(),
        target: Some("10.0.0.7:8080".to_owned()),
        status: AssetStatus::Active,
        pid: None,
        local_listen_addr: None,
        evidence_event_id: Some("ev-1".to_owned()),
        superseded_by: None,
        invalidated_reason: None,
        expires_at: Some(now - ChronoDuration::minutes(5)),
        refresh_artifact_id: Some("verified_script-abc123def456".to_owned()),
        verify_cmd: None,
        last_verified_at: None,
        notes: None,
        ledger_version: 20,
        updated_at: now - ChronoDuration::minutes(10),
    };
    let expired_generic = AssetLeaseRecord {
        id: "sess-expired-generic".to_owned(),
        kind: "session_credential".to_owned(),
        lease_kind: Some(AssetLeaseKind::SessionCredential),
        handle: "tok=old456".to_owned(),
        target: Some("10.0.0.7:8080".to_owned()),
        status: AssetStatus::Active,
        pid: None,
        local_listen_addr: None,
        evidence_event_id: Some("ev-2".to_owned()),
        superseded_by: None,
        invalidated_reason: None,
        expires_at: Some(now - ChronoDuration::seconds(1)),
        refresh_artifact_id: None,
        verify_cmd: None,
        last_verified_at: None,
        notes: None,
        ledger_version: 21,
        updated_at: now - ChronoDuration::minutes(5),
    };
    let live_lease = AssetLeaseRecord {
        id: "sess-healthy".to_owned(),
        kind: "session_credential".to_owned(),
        lease_kind: Some(AssetLeaseKind::SessionCredential),
        handle: "tok=fresh789".to_owned(),
        target: Some("10.0.0.7:8080".to_owned()),
        status: AssetStatus::Active,
        pid: None,
        local_listen_addr: None,
        evidence_event_id: Some("ev-3".to_owned()),
        superseded_by: None,
        invalidated_reason: None,
        expires_at: Some(now + ChronoDuration::minutes(30)),
        refresh_artifact_id: None,
        verify_cmd: None,
        last_verified_at: None,
        notes: None,
        ledger_version: 10,
        updated_at: now,
    };

    assert!(expired_with_script.is_expired_at(now));
    assert!(expired_generic.is_expired_at(now));
    assert!(!live_lease.is_expired_at(now));

    let assets = vec![expired_with_script, expired_generic, live_lease];
    let ctx = FrontierScoringContext::build_at(&[], &[], &assets, &BTreeMap::new(), 5, now);
    assert_eq!(
        ctx.healthy_active_lease_count, 1,
        "expired leases must be excluded from healthy active-lease count"
    );
    assert_eq!(
        ctx.breakthrough_version, 10,
        "expired leases (v20, v21) must not contribute to breakthrough_version"
    );

    let cell = FrontierCell {
        cell_key: "frontier/cell/lease-test".to_owned(),
        surface_key: "http://10.0.0.7:8080/panel".to_owned(),
        dimension: "state_and_identity".to_owned(),
        path_prefix: "/panel".to_owned(),
        state: FrontierCellState::Uncovered,
        trust: FrontierTrust::Confirmed,
        base_priority: 1.0,
        priority_tier: None,
        canonical_dimension: None,
        intent_tags: Default::default(),
        sub_anchors: Default::default(),
        linked_evidence_ids: Default::default(),
        wait_condition: Default::default(),
        active_boosts: Vec::new(),
        reopened_at_version: 0,
        reopen_count: 0,
        closure_proof: Default::default(),
        closure_origin: Default::default(),
        closed_at_version: 0,
        is_decoy_candidate: false,
        zero_gain_streak: 0,
        consecutive_scoped_strikes: 0,
        circuit_broken: false,
        circuit_break_reason: None,
        tried_scopes: Vec::new(),
        reopen_reason: None,
        evidence_event_id: None,
        meta: None,
        created_at_version: 1,
        last_fact_version: None,
        last_priority_breakdown: None,
        ledger_version: 1,
        updated_at: now,
    };
    let slice = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: None,
        invariants: &[],
        active_assets: &assets,
        artifacts: &[],
        prior_invocations: &[],
        evidence: &[],
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 6,
        work_dir: None,
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig::default(),
    });
    assert!(
        slice.contains("[EXPIRED — rerun verified_script-abc123def456 to refresh]"),
        "worker prompt must show refresh_artifact_id for expired lease:\n{slice}"
    );
    assert!(
        slice.contains("[EXPIRED — refresh before reuse]"),
        "worker prompt must show generic EXPIRED warning when no refresh_artifact_id:\n{slice}"
    );
}

#[tokio::test]
async fn test_reusable_handle_sink_and_slice_handoff_projection() {
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;

    use crate::m11_multi_agent_orchestrator::slice_projection::{
        SliceProjectionConfig, SliceProjectionInput, render_probe_slice_structured,
    };
    use crate::m14_frontier_ledger::governance::load_active_assets;
    use crate::m14_frontier_ledger::matrix::SliceHandoff;
    use crate::m14_frontier_ledger::policy::FrontierWavePhase;
    use crate::m14_frontier_ledger::sink::{ingest_frontier_records, ingest_frontier_sink_delta};

    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-handoff");
    let tmp = tempfile::tempdir().unwrap();
    let sink_path = tmp.path().join("frontier_sink.jsonl");

    // 1. Register a reusable handle via `record_kind: "handle"` alias with verify_cmd + notes.
    let line1 = serde_json::json!({
        "record_kind": "handle",
        "id": "fwd-port-18080",
        "lease_kind": "tunnel",
        "handle": "127.0.0.1:18080 -> svc-b:8080",
        "target": "10.0.0.5:8080",
        "local_listen_addr": "127.0.0.1:18080",
        "verify_cmd": "curl -sS -i --connect-timeout 2 http://127.0.0.1:18080/health",
        "notes": "reusable bidirectional local forward to service B"
    });
    std::fs::write(&sink_path, format!("{line1}\n")).unwrap();
    let cursors = StdMutex::new(HashMap::new());
    let rep = ingest_frontier_sink_delta(
        &store,
        &sink_path,
        &cursors,
        &["state_and_identity"],
        Some("ev-handle-1"),
        &author,
    )
    .await
    .unwrap();
    assert_eq!(rep.leases_registered, 1);

    let active = load_active_assets(&store).await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, "fwd-port-18080");
    assert!(active[0].last_verified_at.is_some());
    assert!(active[0].verify_cmd.as_deref().unwrap().contains("18080/health"));
    assert!(active[0].notes.as_deref().unwrap().contains("bidirectional"));

    // 2. Upsert a slice with Synthesizer pre-flight handoff, then update via reprioritize_cells.
    let handoff = SliceHandoff {
        reuse_handles: vec!["fwd-port-18080".to_owned()],
        starting_artifact: Some("scripts/client_helper.py".to_owned()),
        hypothesis: None,
        avoid_pitfalls: vec!["service B rate-limits concurrent bursts; use serial backoff".to_owned()],
    };
    ingest_frontier_records(
        &store,
        &[FrontierSinkRecord {
            uri: "http://10.0.0.5:8080/api".to_owned(),
            dims: vec!["state_and_identity".to_owned()],
            trust: FrontierTrust::Confirmed,
            priority_tier: Some(PriorityTier::High),
            handoff: Some(handoff.clone()),
            ..Default::default()
        }],
        &["state_and_identity"],
        Some("ev-synth-1"),
        &author,
    )
    .await
    .unwrap();

    let cell = FrontierMatrix::get_cell(&store, "http://10.0.0.5:8080/api", "state_and_identity")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cell.handoff(), Some(handoff));

    // Render cold worker slice and verify both focus handoff + pinned active_assets appear cleanly.
    let slice = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: None,
        invariants: &[],
        active_assets: &active,
        artifacts: &[],
        prior_invocations: &[],
        evidence: &[],
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 8,
        work_dir: None,
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig::default(),
    });
    assert!(slice.contains("handoff (synthesizer pre-flight guidance"));
    assert!(slice.contains("reuse_handles: fwd-port-18080"));
    assert!(slice.contains("starting_artifact: scripts/client_helper.py"));
    assert!(slice.contains("avoid_pitfalls: service B rate-limits concurrent bursts"));
    assert!(slice.contains("verify=`curl -sS -i --connect-timeout 2 http://127.0.0.1:18080/health`"));
    assert!(slice.contains("note=\"reusable bidirectional local forward to service B\""));

    // 3. Updating handoff on an existing cell via reprioritize_cells (even at same priority_tier).
    let snap = current_ledger_version(&store).await.unwrap();
    let updated_handoff = SliceHandoff {
        reuse_handles: vec!["fwd-port-18080".to_owned()],
        starting_artifact: None,
        hypothesis: None,
        avoid_pitfalls: vec!["updated pitfall: endpoint requires session cookie".to_owned()],
    };
    let cur_rep = reprioritize_frontier_cells_versioned(
        &store,
        &[ReprioritizeCellSpec {
            surface: "http://10.0.0.5:8080/api".to_owned(),
            dimension: Some("state_and_identity".to_owned()),
            priority_tier: PriorityTier::High,
            reason: "attach updated handoff".to_owned(),
            handoff: Some(updated_handoff.clone()),
            origin_consultant: None,
            resolved_origin: None,
        }],
        snap,
        &author,
    )
    .await
    .unwrap();
    assert_eq!(cur_rep.applied, 1);
    let cell_after = FrontierMatrix::get_cell(&store, "http://10.0.0.5:8080/api", "state_and_identity")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cell_after.handoff(), Some(updated_handoff));

    // 4. Mark the handle stale via sink line and confirm it leaves active_assets.
    let stale_line = serde_json::json!({
        "record_kind": "handle",
        "id": "fwd-port-18080",
        "handle": "127.0.0.1:18080",
        "status": "stale",
        "invalidated_reason": "container restarted"
    });
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(&sink_path).unwrap();
    writeln!(f, "{stale_line}").unwrap();
    drop(f);
    let rep2 = ingest_frontier_sink_delta(
        &store,
        &sink_path,
        &cursors,
        &["state_and_identity"],
        Some("ev-handle-2"),
        &author,
    )
    .await
    .unwrap();
    assert_eq!(rep2.records_ingested, 1);
    let active_after = load_active_assets(&store).await.unwrap();
    assert!(active_after.is_empty(), "stale handle must be archived from active_assets");
}

#[tokio::test]
async fn test_environment_epoch_controls_volatile_fence_idempotently() {
    use crate::m14_frontier_ledger::service_registry::{
        check_and_update_environment_epoch, load_environment_epoch,
    };

    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-epoch");

    // 1. Missing epoch always returns false (fail-closed default).
    assert!(!check_and_update_environment_epoch(&store, None, &author).await.unwrap());
    assert_eq!(load_environment_epoch(&store).await.unwrap(), None);

    // 2. First time seeing epoch-1 persists it and returns false (fresh instance).
    assert!(!check_and_update_environment_epoch(&store, Some("inst-1"), &author).await.unwrap());
    assert_eq!(load_environment_epoch(&store).await.unwrap().as_deref(), Some("inst-1"));

    // 3. Reusing the exact same epoch-1 returns true (skip volatile fence).
    assert!(check_and_update_environment_epoch(&store, Some("inst-1"), &author).await.unwrap());

    // 4. Switching to a new epoch-2 updates persisted epoch and returns false (run volatile fence).
    assert!(!check_and_update_environment_epoch(&store, Some("inst-2"), &author).await.unwrap());
    assert_eq!(load_environment_epoch(&store).await.unwrap().as_deref(), Some("inst-2"));
    assert!(check_and_update_environment_epoch(&store, Some("inst-2"), &author).await.unwrap());
}

#[tokio::test]
async fn test_deep_replan_pivot_promotes_uncovered_slice_above_stale_reopen_and_auto_expires() {
    use crate::m14_frontier_ledger::scheduler::boost_deep_replan_surfaces;

    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-replan-pivot");

    // 1. Seed a stale ReopenCandidate cell (BreakthroughOrReopen tier, ~1.40 score).
    FrontierMatrix::upsert_canonical_cell_with_tier(
        &store,
        "local://work/stale_module",
        "computation_and_transform",
        PriorityTier::Critical.base_score(),
        Some(PriorityTier::Critical),
        FrontierTrust::Confirmed,
        Some("ev-old-1"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::record_cell_result(
        &store,
        None,
        FrontierCellUpdate::new(
            "local://work/stale_module",
            "computation_and_transform",
            FrontierUpdateKind::ScopedTried,
            "ev-old-probe",
            author.clone(),
        )
        .with_scope("initial_pass"),
        3,
    )
    .await
    .unwrap();
    // Reopen it so it sits in DispatchTier::BreakthroughOrReopen.
    let stale_key = frontier_cell_key(
        "local://work/stale_module",
        "computation_and_transform",
    );
    let mut stale_cell = FrontierMatrix::get_cell(
        &store,
        "local://work/stale_module",
        "computation_and_transform",
    )
    .await
    .unwrap()
    .unwrap();
    stale_cell.state = FrontierCellState::ReopenCandidate {
        reason: "prior reopen".to_owned(),
        prior_scopes: BTreeSet::new(),
    };
    stale_cell.zero_gain_streak = 0;
    stale_cell.reopened_at_version = current_ledger_version(&store).await.unwrap();
    store
        .write(BlackboardEntry::new(
            stale_key.clone(),
            BlackboardLayer::Working,
            BlackboardEntryKind::Fact,
            serde_json::to_value(&stale_cell).unwrap(),
            author.clone(),
        ))
        .await
        .unwrap();

    // 2. DeepReplan / Council emits a brand-new Inferred + High slice with a `::sub_anchor`
    //    and grants DeepReplanPivot using the raw emitted URI.
    FrontierMatrix::upsert_canonical_cell_with_tier(
        &store,
        "local://work/orthogonal_pivot::stage2",
        "computation_and_transform",
        PriorityTier::High.base_score(),
        Some(PriorityTier::High),
        FrontierTrust::Inferred,
        Some("ev-replan-1"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    let boosted = boost_deep_replan_surfaces(
        &store,
        &["local://work/orthogonal_pivot::stage2".to_owned()],
        16,
        &author,
    )
    .await
    .unwrap();
    assert_eq!(boosted, 1);

    // 3. Newly pivoted Inferred/High slice MUST jump to DispatchTier::BreakthroughOrReopen
    //    and strictly outrank the stale ReopenCandidate cell in Slot #1.
    let (_, ranked) = FrontierMatrix::peek_ranked_queue(&store).await.unwrap();
    assert_eq!(
        ranked[0].1.surface_key,
        "work/orthogonal_pivot",
        "DeepReplanPivot slice must take Slot #1 ahead of stale ReopenCandidate"
    );
    let pivot_bd = ranked[0]
        .1
        .last_priority_breakdown
        .as_ref()
        .expect("pivot cell must carry breakdown");
    let stale_bd = ranked
        .iter()
        .find(|(_, c)| c.surface_key == "work/stale_module")
        .and_then(|(_, c)| c.last_priority_breakdown.as_ref())
        .expect("stale cell must carry breakdown");
    assert_eq!(
        pivot_bd.dispatch_tier,
        DispatchTier::BreakthroughOrReopen.as_u8()
    );
    assert!(
        pivot_bd.effective_priority > stale_bd.effective_priority,
        "DeepReplanPivot score ({:.4}) must strictly exceed stale ReopenCandidate ({:.4})",
        pivot_bd.effective_priority,
        stale_bd.effective_priority
    );

    // 4. Once probed (ScopedTried, zero_gain_streak > 0), DeepReplanPivot auto-expires so
    //    it never pins the queue permanently.
    FrontierMatrix::record_cell_result(
        &store,
        None,
        FrontierCellUpdate::new(
            "work/orthogonal_pivot",
            "computation_and_transform",
            FrontierUpdateKind::ScopedTried,
            "ev-pivot-probe",
            author.clone(),
        )
        .with_scope("pivot_test"),
        3,
    )
    .await
    .unwrap();
    let (_, ranked_after) = FrontierMatrix::peek_ranked_queue(&store).await.unwrap();
    assert_eq!(
        ranked_after[0].1.surface_key,
        "work/stale_module",
        "after probing the pivot cell, DeepReplanPivot must auto-expire and yield Slot #1"
    );
}
