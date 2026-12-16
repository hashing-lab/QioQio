use std::collections::BTreeSet;

use chrono::Utc;
use qioqio_core::{AgentId, InMemoryBlackboardStore};

use crate::m11_multi_agent_orchestrator::{
    SliceProjectionConfig, SliceProjectionInput, render_probe_slice_structured_with_context,
};

use super::super::coalesce::ShortToken;
use super::super::curation::{UpsertTopologyEdgeSpec, upsert_topology_edges_versioned};
use super::super::dimensions::{AnalysisAspect, WaitCondition};
use super::super::governance::{
    AssetLeaseRecord, AssetStatus, load_active_assets, mark_asset_stale,
    register_asset_lease_with_origin,
};
use super::super::lease_host::AssetLeaseKind;
use super::super::matrix::{
    FrontierCellState, FrontierMatrix, FrontierTrust, SliceHandoff,
};
use super::super::policy::{BoostReason, FrontierWavePhase, MAX_PREREQ_LEASE_BONUS};
use super::super::scheduler::refresh_reachability_bottleneck_boosts;
use super::super::service_registry::{
    EndpointMutability, EntityAlias, EntityKind, ServiceFingerprint, ServiceIdentityRecord,
    apply_volatile_binding_fence, load_service_identities, register_service_identity,
};
use super::{
    AccessEdge, ChannelFidelity, EdgeStatus, ORIGIN_ENTITY_ID, compute_access_edge_id,
    load_access_edges, resolve_best_access_path, upsert_access_edge,
};

fn mk_lease(id: &str, kind: AssetLeaseKind, target: &str, listen: Option<&str>) -> AssetLeaseRecord {
    AssetLeaseRecord {
        id: id.to_owned(),
        kind: kind.as_str().to_owned(),
        lease_kind: Some(kind),
        handle: listen.unwrap_or("handle://live").to_owned(),
        target: Some(target.to_owned()),
        status: AssetStatus::Active,
        pid: None,
        local_listen_addr: listen.map(str::to_owned),
        evidence_event_id: None,
        superseded_by: None,
        invalidated_reason: None,
        expires_at: None,
        refresh_artifact_id: None,
        verify_cmd: None,
        last_verified_at: Some(Utc::now()),
        notes: None,
        ledger_version: 0,
        updated_at: Utc::now(),
    }
}

#[tokio::test]
async fn lease_derives_edge_prefers_higher_fidelity_and_invalidates_without_ghost_paths() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test");

    // 1. Constrained stateless forward edge: origin -> edge-gw -> backend-svc.
    upsert_access_edge(
        &store,
        AccessEdge {
            edge_id: String::new(),
            from_entity: ORIGIN_ENTITY_ID.to_owned(),
            to_entity: "10.0.1.10:80".to_owned(),
            fidelity: ChannelFidelity::Direct,
            lease_id: None,
            bidirectional: true,
            constraint_keys: Vec::new(),
            status: EdgeStatus::Active,
            ledger_version: 0,
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();
    upsert_access_edge(
        &store,
        AccessEdge {
            edge_id: String::new(),
            from_entity: "10.0.1.10:80".to_owned(),
            to_entity: "172.20.0.4:22".to_owned(),
            fidelity: ChannelFidelity::StatelessForward,
            lease_id: None,
            bidirectional: false,
            constraint_keys: vec![ShortToken::from_trimmed("serial_only").unwrap()],
            status: EdgeStatus::Active,
            ledger_version: 0,
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();

    // Register logical alias `storage-node` -> `172.20.0.4:22` (plus verify loopback is ignored).
    register_service_identity(
        &store,
        ServiceIdentityRecord {
            service_id: "svc-storage".to_owned(),
            current_endpoint: "172.20.0.4:22".to_owned(),
            previous_endpoints: Vec::new(),
            mutability: EndpointMutability::Volatile,
            entity_kind: EntityKind::HostOrService,
            aliases: vec![EntityAlias {
                value: "192.168.20.30:22".to_owned(),
                volatile: false,
            }],
            fingerprint: ServiceFingerprint::default(),
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();

    let edges = load_access_edges(&store).await.unwrap();
    let assets = load_active_assets(&store).await.unwrap();
    let svcs = load_service_identities(&store).await.unwrap();

    let path1 = resolve_best_access_path("192.168.20.30:22", &edges, &assets, &svcs)
        .expect("alias must resolve constrained 2-hop path");
    assert_eq!(path1.bottleneck_fidelity, ChannelFidelity::StatelessForward);
    assert_eq!(path1.hops.len(), 2);

    // 2. Register a live persistent tunnel lease -> hot-path auto-derives higher-fidelity edge.
    let tun = mk_lease(
        "fwd-storage-10804",
        AssetLeaseKind::Tunnel,
        "172.20.0.4:22",
        Some("10.0.1.10:10804"),
    );
    register_asset_lease_with_origin(&store, tun, Some("10.0.1.10:80"), &author)
        .await
        .unwrap();

    let edges2 = load_access_edges(&store).await.unwrap();
    let assets2 = load_active_assets(&store).await.unwrap();
    let path2 = resolve_best_access_path("172.20.0.4:22", &edges2, &assets2, &svcs)
        .expect("higher-fidelity tunnel path must be selected");
    assert_eq!(
        path2.bottleneck_fidelity,
        ChannelFidelity::StatefulBidirectional
    );
    assert_eq!(path2.lease_ids(), vec!["fwd-storage-10804".to_owned()]);

    // Render into slice focus header: 1 compact access_path line + merged reuse_handles.
    let (mut cell, _) = FrontierMatrix::upsert_canonical_cell(
        &store,
        "tcp://172.20.0.4:22",
        AnalysisAspect::StateAndIdentity.as_str(),
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();
    cell.set_handoff(&SliceHandoff {
        reuse_handles: vec!["existing-handle".to_owned()],
        starting_artifact: None,
        hypothesis: None,
        avoid_pitfalls: Vec::new(),
    });
    let rendered = render_probe_slice_structured_with_context(
        SliceProjectionInput {
            cell: &cell,
            phase: FrontierWavePhase::BreadthFirst,
            mission_context: None,
            invariants: &[],
            active_assets: &assets2,
            artifacts: &[],
            prior_invocations: &[],
            evidence: &[],
            curations: &[],
            fallback_core_facts: &[],
            iron_rules: &[],
            max_steps: 12,
            work_dir: None,
            artifacts_dir: None,
            active_sibling_slots: Vec::new(),
            config: SliceProjectionConfig::default(),
        },
        &[],
        &[],
        Some(&path2),
    );
    assert!(rendered.contains("access_path: origin --[direct]--> 10.0.1.10:80 --[fwd-storage-10804@10.0.1.10:10804]--> 172.20.0.4:22 (stateful_bidirectional)"));
    assert!(rendered.contains("reuse_handles: fwd-storage-10804, existing-handle"));

    // 3. Marking lease stale immediately invalidates derived edge -> zero ghost path!
    assert!(
        mark_asset_stale(&store, "fwd-storage-10804", "tunnel closed", None, None, &author)
            .await
            .unwrap()
    );
    let edges3 = load_access_edges(&store).await.unwrap();
    let assets3 = load_active_assets(&store).await.unwrap();
    let path3 = resolve_best_access_path("172.20.0.4:22", &edges3, &assets3, &svcs)
        .expect("falls back cleanly to non-lease edge");
    assert_eq!(path3.bottleneck_fidelity, ChannelFidelity::StatelessForward);
    assert!(path3.lease_ids().is_empty());
}

#[tokio::test]
async fn bottleneck_boost_wires_unblock_reachability_and_reclaims_on_live_lease() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("synth");

    // Upstream gateway cell (Uncovered, DependencyAndPivot) + already-tried cell (must NOT be boosted).
    let (up_open, _) = FrontierMatrix::upsert_canonical_cell(
        &store,
        "http://10.0.1.10/admin",
        AnalysisAspect::DependencyAndPivot.as_str(),
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();
    let (mut up_tried, _) = FrontierMatrix::upsert_canonical_cell(
        &store,
        "http://10.0.1.10/static",
        AnalysisAspect::DataflowAndInput.as_str(),
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();
    up_tried.state = FrontierCellState::ScopedTried {
        scopes: BTreeSet::from(["static_probe_v1".to_owned()]),
        tried_scopes: Vec::new(),
        expandable: true,
        attempts: 1,
        last_event_id: "ev-static".to_owned(),
    };
    FrontierMatrix::write_cell(&store, &up_tried, &author)
        .await
        .unwrap();

    // Downstream target blocked via constrained StatelessForward edge through 10.0.1.10.
    let (down, _) = FrontierMatrix::upsert_canonical_cell(
        &store,
        "tcp://172.20.0.4:22",
        AnalysisAspect::StateAndIdentity.as_str(),
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &[],
        WaitCondition::AwaitingReachability {
            target_host: "172.20.0.4:22".to_owned(),
        },
        &author,
    )
    .await
    .unwrap()
    .unwrap();

    upsert_access_edge(
        &store,
        AccessEdge {
            edge_id: String::new(),
            from_entity: ORIGIN_ENTITY_ID.to_owned(),
            to_entity: "10.0.1.10".to_owned(),
            fidelity: ChannelFidelity::Direct,
            lease_id: None,
            bidirectional: true,
            constraint_keys: Vec::new(),
            status: EdgeStatus::Active,
            ledger_version: 0,
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();
    upsert_access_edge(
        &store,
        AccessEdge {
            edge_id: String::new(),
            from_entity: "10.0.1.10".to_owned(),
            to_entity: "172.20.0.4:22".to_owned(),
            fidelity: ChannelFidelity::StatelessForward,
            lease_id: None,
            bidirectional: false,
            constraint_keys: Vec::new(),
            status: EdgeStatus::Active,
            ledger_version: 0,
            updated_at: Utc::now(),
        },
        &author,
    )
    .await
    .unwrap();

    let boosted = refresh_reachability_bottleneck_boosts(&store, &author)
        .await
        .unwrap();
    assert_eq!(boosted, 1, "only the dispatchable Uncovered upstream cell must be boosted");

    let all = FrontierMatrix::load_all(&store).await.unwrap();
    let up_open_after = all.iter().find(|c| c.cell_key == up_open.cell_key).unwrap();
    let up_tried_after = all.iter().find(|c| c.cell_key == up_tried.cell_key).unwrap();
    assert_eq!(up_open_after.active_boosts.len(), 1);
    assert_eq!(
        up_open_after.active_boosts[0].reason,
        BoostReason::UnblockReachability
    );
    assert!(up_open_after.active_boosts[0].bonus <= MAX_PREREQ_LEASE_BONUS);
    assert!(up_tried_after.active_boosts.is_empty());

    // Registering live tunnel unlocks downstream AND automatically reclaims UnblockReachability boost!
    let tun = mk_lease(
        "tun-storage",
        AssetLeaseKind::Tunnel,
        "172.20.0.4:22",
        Some("10.0.1.10:10804"),
    );
    register_asset_lease_with_origin(&store, tun, Some("10.0.1.10"), &author)
        .await
        .unwrap();

    let all_after = FrontierMatrix::load_all(&store).await.unwrap();
    let down_after = all_after.iter().find(|c| c.cell_key == down.cell_key).unwrap();
    let up_reclaimed = all_after
        .iter()
        .find(|c| c.cell_key == up_open.cell_key)
        .unwrap();
    assert_eq!(down_after.wait_condition, WaitCondition::None);
    assert!(
        down_after.state.is_dispatchable(),
        "downstream cell must become dispatchable on live tunnel lease"
    );
    assert!(
        up_reclaimed.active_boosts.is_empty(),
        "UnblockReachability boost lease must be reclaimed immediately once downstream unlocks"
    );
}

#[tokio::test]
async fn curation_upsert_topology_enforces_guards_and_volatile_alias_fence() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("synth");

    let specs = vec![UpsertTopologyEdgeSpec {
        from_entity: Some("10.0.1.10:80".to_owned()),
        to_entity: "172.20.0.3:80".to_owned(),
        fidelity: ChannelFidelity::StatelessForward,
        bidirectional: false,
        constraint_keys: vec!["serial_only".to_owned(), "bad key with spaces".to_owned()],
        status: None,
        aliases: vec![
            "192.168.10.20:80".to_owned(),
            "127.0.0.1:10803".to_owned(), // loopback MUST be ignored
        ],
        reason: "logical forward relay".to_owned(),
    }];
    let rep = upsert_topology_edges_versioned(&store, &specs, 1, &author)
        .await
        .unwrap();
    assert_eq!(rep.applied, 1);

    let svcs = load_service_identities(&store).await.unwrap();
    assert_eq!(svcs.len(), 1);
    assert_eq!(svcs[0].aliases.len(), 1);
    assert_eq!(svcs[0].aliases[0].value, "192.168.10.20:80");

    // Stale destructive update against a newer edge version must be rejected.
    let stale_rep = upsert_topology_edges_versioned(
        &store,
        &[UpsertTopologyEdgeSpec {
            from_entity: Some("10.0.1.10:80".to_owned()),
            to_entity: "172.20.0.3:80".to_owned(),
            fidelity: ChannelFidelity::StatelessForward,
            bidirectional: false,
            constraint_keys: Vec::new(),
            status: Some(EdgeStatus::Stale),
            aliases: Vec::new(),
            reason: "stale snapshot attempt".to_owned(),
        }],
        0,
        &author,
    )
    .await
    .unwrap();
    assert_eq!(stale_rep.skipped_stale, 1);
    assert_eq!(stale_rep.applied, 0);

    // Volatile alias is pruned when volatile binding fence runs on epoch change.
    let mut svc_vol = svcs[0].clone();
    svc_vol.aliases.push(EntityAlias {
        value: "172.20.0.99:80".to_owned(),
        volatile: true,
    });
    register_service_identity(&store, svc_vol, &author)
        .await
        .unwrap();
    let _ = apply_volatile_binding_fence(
        &store,
        &BTreeSet::from(["10.0.1.10:80".to_owned()]),
        &author,
    )
    .await
    .unwrap();
    let svcs_after = load_service_identities(&store).await.unwrap();
    assert_eq!(svcs_after[0].aliases.len(), 1);
    assert_eq!(svcs_after[0].aliases[0].value, "192.168.10.20:80");
    assert!(!compute_access_edge_id("10.0.1.10:80", "172.20.0.3:80", ChannelFidelity::StatelessForward, None).is_empty());
}
