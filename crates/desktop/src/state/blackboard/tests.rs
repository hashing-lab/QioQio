use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore, IntentClaim,
};
use qioqio_plugins::m04_state_blackboard::{
    AttemptRecord, AttemptStatus, DeliverableRecord, DeliverableStatus, EvidenceGrade, InputScope,
    JsonlGitConfig, JsonlGitStore, SqliteWalStore,
};
use qioqio_plugins::m14_frontier_ledger::{
    AssetLeaseRecord, AssetStatus, FrontierCell, FrontierCellState, FrontierTrust,
    PrefixDampingRecord, asset_lease_storage_key, frontier_cell_key, prefix_damping_storage_key,
};
use serde_json::json;

use super::*;

fn test_rt() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio current_thread runtime")
}

#[test]
fn reads_and_mutates_real_jsonl_git_store_with_session_first_priority() {
    let rt = test_rt();
    let workdir = tempfile::tempdir().expect("workdir");
    let session_dir = tempfile::tempdir().expect("session_dir");

    // Write via desktop API -> creates <session_dir>/blackboard.jsonl in real JsonlGitStore format.
    let (path, ver) = write_blackboard_entry(
        &rt,
        Some(workdir.path()),
        Some(session_dir.path()),
        "auth/strategy",
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        r#"{"summary":"JWT RS256 verified","issuer":"auth.internal"}"#,
        "user",
    )
    .expect("write core fact");
    assert_eq!(path, session_dir.path().join("blackboard.jsonl"));
    assert_eq!(ver, 1);

    // Backend JsonlGitStore MUST be able to open and read the exact file without corruption.
    let real_store = JsonlGitStore::open(JsonlGitConfig::new(&path)).expect("reopen JsonlGitStore");
    let claimed = rt
        .block_on(real_store.claim_intent(IntentClaim::new(
            "crates/desktop/src/ui/shell/mod.rs",
            AgentId::from_string("worker-ui"),
            180,
            Some("Refactoring right dock".to_owned()),
        )))
        .expect("claim intent");
    assert!(claimed);

    let snap = load_blackboard_snapshot(&rt, Some(workdir.path()), Some(session_dir.path()));
    assert_eq!(snap.backend, BlackboardBackendKind::JsonlGit);
    assert!(snap.load_error.is_none());
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(snap.entries[0].key, "auth/strategy");
    assert_eq!(snap.entries[0].layer, BlackboardLayer::Core);
    assert_eq!(snap.intents.len(), 1);
    assert_eq!(snap.intents[0].owner.as_str(), "worker-ui");

    // Promote/demote layer & release intent lock & delete entry
    let ver2 = move_blackboard_entry_layer(
        &rt,
        Some(workdir.path()),
        Some(session_dir.path()),
        "auth/strategy",
        BlackboardLayer::Archive,
        "user",
    )
    .expect("archive entry");
    assert_eq!(ver2, 2);

    let released = release_blackboard_intent(
        &rt,
        Some(workdir.path()),
        Some(session_dir.path()),
        "crates/desktop/src/ui/shell/mod.rs",
        "worker-ui",
    )
    .expect("release intent");
    assert!(released);

    let snap2 = load_blackboard_snapshot(&rt, Some(workdir.path()), Some(session_dir.path()));
    assert_eq!(snap2.entries[0].layer, BlackboardLayer::Archive);
    assert!(snap2.intents.is_empty());

    let deleted = delete_blackboard_entry(
        &rt,
        Some(workdir.path()),
        Some(session_dir.path()),
        "auth/strategy",
        "user",
    )
    .expect("delete entry");
    assert!(deleted);

    let snap3 = load_blackboard_snapshot(&rt, Some(workdir.path()), Some(session_dir.path()));
    assert!(snap3.entries.is_empty());
}

#[test]
fn reads_sqlite_wal_store_with_ledger_frontier_governance_and_exports_dag_html() {
    let rt = test_rt();
    let session_dir = tempfile::tempdir().expect("session_dir");
    let db_path = session_dir.path().join("blackboard.sqlite");
    let store = SqliteWalStore::open(&db_path).expect("open sqlite store");
    let now = Utc::now();

    rt.block_on(async {
        store
            .write(BlackboardEntry::new(
                "fact/admin_role",
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                json!({"summary": "Export endpoint lacks tenant scope check"}),
                AgentId::from_string("auditor-1"),
            ))
            .await
            .unwrap();

        let attempt = AttemptRecord {
            id: "att-export-idor".to_owned(),
            target: "POST /api/export".to_owned(),
            vector: "auth:role_b".to_owned(),
            input_scope: InputScope::from_items(&["tenant_a", "tenant_b"], "cross-tenant export"),
            grade: EvidenceGrade::ScopedTried,
            status: AttemptStatus::ReopenCandidate,
            evidence_event_id: "ev-tool-42".to_owned(),
            command_snapshot: Some("curl -X POST /api/export -H 'X-Role: b'".to_owned()),
            exit_code: Some(0),
            from_facts: vec!["fact/admin_role".to_owned()],
            note: Some("Reopened after discovering tenant bypass".to_owned()),
            reopened_by_fact: Some("fact/admin_role".to_owned()),
            author: AgentId::from_string("auditor-2"),
            created_at: now,
            updated_at: now,
        };
        store
            .write(BlackboardEntry::new(
                format!("{ATTEMPT_KEY_PREFIX}{}", attempt.id),
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&attempt).unwrap(),
                AgentId::from_string("auditor-2"),
            ))
            .await
            .unwrap();

        let deliv = DeliverableRecord {
            id: "deliv-idor-poc".to_owned(),
            name: "Cross-tenant Export PoC".to_owned(),
            kind: "poc".to_owned(),
            value: "tests/poc_export_idor.py".to_owned(),
            value_hash: "deadbeef".to_owned(),
            evidence_event_id: Some("ev-verify-99".to_owned()),
            from_facts: vec!["fact/admin_role".to_owned()],
            status: DeliverableStatus::Verified,
            verifier: Some("pytest".to_owned()),
            verification_detail: Some("1 passed".to_owned()),
            author: AgentId::from_string("auditor-2"),
            recorded_at: now,
            verified_at: Some(now),
        };
        store
            .write(BlackboardEntry::new(
                format!("{DELIVERABLE_KEY_PREFIX}{}", deliv.id),
                BlackboardLayer::Core,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&deliv).unwrap(),
                AgentId::from_string("auditor-2"),
            ))
            .await
            .unwrap();

        let cell_key = frontier_cell_key("POST /api/export", "auth:role_b");
        let cell = FrontierCell {
            cell_key: cell_key.clone(),
            surface_key: "POST /api/export".to_owned(),
            dimension: "auth:role_b".to_owned(),
            path_prefix: "/api".to_owned(),
            state: FrontierCellState::Verified {
                evidence_event_id: "ev-verify-99".to_owned(),
            },
            base_priority: 1.0,
            is_decoy_candidate: false,
            trust: FrontierTrust::Confirmed,
            consecutive_scoped_strikes: 0,
            zero_gain_streak: 0,
            circuit_broken: false,
            circuit_break_reason: None,
            last_fact_version: Some(1),
            evidence_event_id: None,
            meta: None,
            tried_scopes: Vec::new(),
            reopen_reason: None,
            canonical_dimension: None,
            intent_tags: Default::default(),
            sub_anchors: Default::default(),
            linked_evidence_ids: Default::default(),
            wait_condition: Default::default(),
            priority_tier: None,
            active_boosts: Vec::new(),
            created_at_version: 0,
            reopened_at_version: 0,
            reopen_count: 0,
            closure_proof: Default::default(),
            closure_origin: Default::default(),
            closed_at_version: 0,
            last_priority_breakdown: None,
            ledger_version: 0,
            updated_at: now,
        };
        store
            .write(BlackboardEntry::new(
                cell_key,
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&cell).unwrap(),
                AgentId::from_string("orchestrator"),
            ))
            .await
            .unwrap();

        let asset = AssetLeaseRecord {
            id: "cookie-admin".to_owned(),
            kind: "cookie".to_owned(),
            lease_kind: None,
            handle: "sess_admin_***".to_owned(),
            target: Some("POST /api/export".to_owned()),
            status: AssetStatus::Stale,
            pid: None,
            local_listen_addr: None,
            evidence_event_id: Some("ev-401".to_owned()),
            superseded_by: None,
            invalidated_reason: Some("401 Unauthorized".to_owned()),
            expires_at: None,
            refresh_artifact_id: None,
            verify_cmd: None,
            last_verified_at: None,
            notes: None,
            ledger_version: 0,
            updated_at: now,
        };
        store
            .write(BlackboardEntry::new(
                asset_lease_storage_key(&asset.id),
                BlackboardLayer::Archive,
                BlackboardEntryKind::Fact,
                serde_json::to_value(&asset).unwrap(),
                AgentId::from_string("m04"),
            ))
            .await
            .unwrap();

        let damping = PrefixDampingRecord {
            path_prefix: "/static".to_owned(),
            last_skeleton_hash: Some("a1b2c3".to_owned()),
            consecutive_identical_count: 6,
            damped: true,
            weight_multiplier: 0.1,
            updated_at: now,
        };
        store
            .write(BlackboardEntry::new(
                prefix_damping_storage_key(&damping.path_prefix),
                BlackboardLayer::Working,
                BlackboardEntryKind::Hint,
                serde_json::to_value(&damping).unwrap(),
                AgentId::from_string("m04"),
            ))
            .await
            .unwrap();
    });

    let snap = load_blackboard_snapshot(&rt, None, Some(session_dir.path()));
    assert_eq!(snap.backend, BlackboardBackendKind::SqliteWal);
    assert!(snap.load_error.is_none());
    assert!(snap.has_ledger_data());
    assert!(snap.has_frontier_data());
    assert!(snap.has_lineage_data());
    assert_eq!(snap.attempts.len(), 1);
    assert_eq!(snap.deliverables.len(), 1);
    assert_eq!(snap.frontier_cells.len(), 1);
    assert_eq!(snap.frontier_summary.verified, 1);
    assert_eq!(snap.stale_asset_count(), 1);
    assert_eq!(snap.damped_prefix_count(), 1);
    assert!(!snap.dag_edges.is_empty());

    let html_path =
        export_blackboard_dag_html_file(&snap, None, Some(session_dir.path())).expect("export html");
    assert!(html_path.is_file());
    let html = std::fs::read_to_string(&html_path).expect("read html");
    assert!(html.contains("Evidence &amp; Causal DAG"));
    assert!(html.contains("Cross-tenant Export PoC"));
}

#[test]
fn reads_legacy_flat_jsonl_and_migrates_cleanly_on_write() {
    let rt = test_rt();
    let session_dir = tempfile::tempdir().expect("session_dir");
    let legacy_path = session_dir.path().join("blackboard.jsonl");
    std::fs::write(
        &legacy_path,
        concat!(
            r#"{"key":"plan/step1","owner":"agent-a","status":"core","value":"verified"}"#,
            "\n"
        ),
    )
    .expect("write legacy");

    let snap = load_blackboard_snapshot(&rt, None, Some(session_dir.path()));
    assert_eq!(snap.backend, BlackboardBackendKind::LegacyJsonl);
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(snap.entries[0].key, "plan/step1");
    assert_eq!(snap.entries[0].layer, BlackboardLayer::Core);

    // Next write upgrades the file to real JsonlGitStore format while preserving existing entry.
    write_blackboard_entry(
        &rt,
        None,
        Some(session_dir.path()),
        "note/follow_up",
        BlackboardLayer::Working,
        BlackboardEntryKind::Hint,
        "Check rate limits",
        "user",
    )
    .expect("write and migrate");

    let snap_after = load_blackboard_snapshot(&rt, None, Some(session_dir.path()));
    assert_eq!(snap_after.backend, BlackboardBackendKind::JsonlGit);
    assert_eq!(snap_after.entries.len(), 2);
}
