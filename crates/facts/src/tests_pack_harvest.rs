use std::collections::BTreeMap;

use rusqlite::Connection;
use serde_json::json;

use crate::*;

fn make_fact(
    vault: &str,
    visibility: Visibility,
    kind: FactKind,
    title: &str,
    claim: &str,
    surface: &str,
) -> NewFactInput {
    NewFactInput {
        vault: vault.to_owned(),
        visibility,
        kind,
        title: title.to_owned(),
        claim: claim.to_owned(),
        excerpt: None,
        surface: surface.to_owned(),
        dimension: AnalysisAspect::ComputationAndTransform,
        sub_anchors: vec!["AnchorFn".to_owned()],
        scope: ScopeSpec {
            subject: "runtime-engine".to_owned(),
            component: "optimizer".to_owned(),
            version_range: "1.0..1.2".to_owned(),
            environment: "linux-x64".to_owned(),
            preconditions: vec![],
            attributes: BTreeMap::new(),
        },
        testability: Testability::TestableNow,
        requested_status: Some(VerificationStatus::Verified),
        lifecycle: Some(LifecycleState::Active),
        closure_proof: None,
        tested_scope: None,
        untested_gap: None,
        outcome_class: OutcomeClass::TargetBehavior,
        wait_condition: None,
        skill_refs: vec![],
        tags: vec!["opt".to_owned()],
        origin: OriginRef::human("alice"),
        evidence: vec![NewEvidenceInput {
            relation: EvidenceRelation::Supports,
            evidence_kind: EvidenceKind::DeterministicCheck,
            locator: "/home/alice/secrets/run.log".to_owned(),
            content_sha256: None,
            summary: "verified with token sk-ant-secret1234567890abcdef".to_owned(),
            upstream_lineage_key: Some("lin-1".to_owned()),
            ext: BTreeMap::new(),
        }],
        host_verified_evidence: true,
        source_bundle_id: None,
        ext: BTreeMap::new(),
    }
}

#[test]
fn pack_export_enforces_shareable_only_redacts_secrets_and_roundtrips_archive_and_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let src = FactStore::open_in_memory().unwrap();

    // Private fact MUST NOT be exported by default
    let priv_in = make_fact(
        "domain/eng",
        Visibility::Private,
        FactKind::Invariant,
        "Confidential finding",
        "Private detail in /home/alice/private.txt",
        "eng::priv::Fn",
    );
    src.record_fact(priv_in).unwrap();

    // Shareable fact containing a secret + home path MUST be exported AND redacted
    let share_in = make_fact(
        "domain/eng",
        Visibility::Shareable,
        FactKind::Mechanism,
        "Public mechanism",
        "Triggered via /home/alice/repro.js with api_key=abcd1234567890xyz",
        "eng::pub::Fn",
    );
    let (share_fact, _) = src.record_fact(share_in).unwrap();

    let redactor = DefaultPackRedactor::strict();

    // 1. Export deterministic Dir
    let dir_out = tmp.path().join("pack_dir");
    let dir_rep = export_pack(
        &src,
        &dir_out,
        &ExportOptions {
            vaults: vec!["domain/eng".to_owned()],
            format: PackFormat::Dir,
            include_summary_md: true,
            ..Default::default()
        },
        &redactor,
    )
    .unwrap();
    assert_eq!(dir_rep.manifest.record_counts.facts, 1);
    assert!(dir_rep.manifest.redaction_report.secrets_redacted >= 2);
    assert!(dir_rep.manifest.redaction_report.local_paths_redacted >= 2);
    assert!(dir_out.join("SUMMARY.md").is_file());

    // Directory pack containing human-readable SUMMARY.md must also import cleanly.
    let dir_dst = FactStore::open_in_memory().unwrap();
    let dir_imp = import_pack(
        &dir_dst,
        &dir_out,
        &ImportOptions {
            target_vault: Some("imported/dir_eng".to_owned()),
            dry_run: false,
        },
    )
    .expect("directory pack with SUMMARY.md must import cleanly");
    assert_eq!(dir_imp.facts_inserted, 1);

    // 2. Export deterministic .ofpack.tar.gz archive
    let tar_out = tmp.path().join("bundle.ofpack.tar.gz");
    let tar_rep = export_pack(
        &src,
        &tar_out,
        &ExportOptions {
            vaults: vec!["domain/eng".to_owned()],
            format: PackFormat::Archive,
            ..Default::default()
        },
        &redactor,
    )
    .unwrap();
    assert_eq!(tar_rep.manifest.record_counts.facts, 1);
    assert!(tar_rep.bytes_written > 0);

    // 3. Import archive into a fresh store and verify redacted text + idempotency
    let dst = FactStore::open_in_memory().unwrap();
    let imp1 = import_pack(
        &dst,
        &tar_out,
        &ImportOptions {
            target_vault: Some("imported/eng".to_owned()),
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(imp1.facts_inserted, 1);
    assert_eq!(imp1.evidence_inserted, 1);

    let loaded = dst.get_detail(&share_fact.id, true, true).unwrap();
    assert_eq!(loaded.fact.vault, "imported/eng");
    assert!(!loaded.fact.claim.contains("/home/alice/"));
    assert!(!loaded.fact.claim.contains("abcd1234567890xyz"));
    assert!(loaded.fact.claim.contains("<LOCAL_HOME>/"));
    assert!(loaded.fact.claim.contains("[REDACTED_SECRET]"));
    assert!(!loaded.evidence[0].summary.contains("sk-ant-secret"));

    // Idempotent second import skips identical record
    let imp2 = import_pack(
        &dst,
        &tar_out,
        &ImportOptions {
            target_vault: Some("imported/eng".to_owned()),
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(imp2.facts_inserted, 0);
    assert_eq!(imp2.facts_skipped_identical, 1);
}

#[test]
fn pack_import_rejects_tampered_checksum_and_marks_opposing_claims_contested() {
    let tmp = tempfile::tempdir().unwrap();
    let src = FactStore::open_in_memory().unwrap();

    // Source exports a Shareable NegativeFinding on `eng::opt::Pass`
    let mut neg = make_fact(
        "domain/eng",
        Visibility::Shareable,
        FactKind::NegativeFinding,
        "Pass showed no defect in sync mode",
        "No defect observed in bounded sample.",
        "eng::opt::Pass",
    );
    neg.closure_proof = Some(ClosureProofKind::BoundedSample);
    neg.tested_scope = Some("sync only".to_owned());
    neg.untested_gap = Some("async callback path".to_owned());
    src.record_fact(neg).unwrap();

    let dir_out = tmp.path().join("neg_pack");
    export_pack(
        &src,
        &dir_out,
        &ExportOptions {
            format: PackFormat::Dir,
            ..Default::default()
        },
        &DefaultPackRedactor::strict(),
    )
    .unwrap();

    // Target already has a locally verified Mechanism on the exact same (surface, dimension, subject)
    let dst = FactStore::open_in_memory().unwrap();
    let pos = make_fact(
        "domain/eng",
        Visibility::Private,
        FactKind::Mechanism,
        "Pass drops guard under async callback",
        "Reproduced guard drop on eng::opt::Pass.",
        "eng::opt::Pass",
    );
    let (local_pos, _) = dst.record_fact(pos).unwrap();

    let imp = import_pack(&dst, &dir_out, &ImportOptions::default()).unwrap();
    assert_eq!(imp.facts_inserted, 1);
    assert_eq!(imp.conflicts_marked_contested, 1);
    let refreshed = dst.get_fact(&local_pos.id).unwrap();
    assert_eq!(refreshed.dispute_state, DisputeState::Contested);

    // Tampering facts.jsonl MUST fail closed with PackIntegrity
    let facts_file = dir_out.join("facts.jsonl");
    let mut content = std::fs::read_to_string(&facts_file).unwrap();
    content.push(' ');
    std::fs::write(&facts_file, content).unwrap();
    let fresh = FactStore::open_in_memory().unwrap();
    assert!(matches!(
        import_pack(&fresh, &dir_out, &ImportOptions::default()),
        Err(FactError::PackIntegrity(_))
    ));
}

#[test]
fn m14_blackboard_harvest_and_legacy_importers_work_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let m14_db = tmp.path().join("blackboard.db");
    {
        let conn = Connection::open(&m14_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE bb_entries (
                key TEXT PRIMARY KEY,
                value_json TEXT NOT NULL,
                author TEXT,
                updated_at TEXT,
                updated_at_micros INTEGER
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO bb_entries VALUES (?1, ?2, ?3, ?4, 1)",
            (
                "frontier/evidence/ev1",
                json!({
                    "kind": "verified_deliverable",
                    "summary": "Verified parser bypass under boundary condition",
                    "surface_key": "svc::parser::decode",
                    "evidence_event_id": "ev-999"
                })
                .to_string(),
                "worker-1",
                "2026-12-18T00:00:00Z",
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO bb_entries VALUES (?1, ?2, ?3, ?4, 2)",
            (
                "frontier/invariant/inv1",
                json!({
                    "key": "max_frame_size",
                    "rule": "Frame header length is capped at 65535 bytes.",
                    "retired": false
                })
                .to_string(),
                "synth",
                "2026-12-18T00:00:01Z",
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO bb_entries VALUES (?1, ?2, ?3, ?4, 3)",
            (
                "frontier/brief/b1",
                json!({
                    "carrier_key": "svc::parser::decode",
                    "disproved_boundaries": [
                        {
                            "summary": "ASCII inputs rejected by length check",
                            "tested_scope": "ASCII only",
                            "untested_gap": "UTF-8 multibyte framing"
                        }
                    ]
                })
                .to_string(),
                "synth",
                "2026-12-18T00:00:02Z",
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO bb_entries VALUES (?1, ?2, ?3, ?4, 4)",
            (
                "frontier/reachability/e1",
                json!({
                    "from_entity": "gateway",
                    "to_entity": "backend-a",
                    "fidelity": "stateful_bidirectional",
                    "constraint_keys": ["auth_cookie"],
                    "status": "active"
                })
                .to_string(),
                "worker-1",
                "2026-12-18T00:00:03Z",
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO bb_entries VALUES (?1, ?2, ?3, ?4, 5)",
            (
                "frontier/alias_overlay/a1",
                json!({
                    "supersedes_prefix": "old-host:8080",
                    "active_prefix": "new-host:8080",
                    "reason": "container restarted"
                })
                .to_string(),
                "synth",
                "2026-12-18T00:00:04Z",
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO bb_entries VALUES (?1, ?2, ?3, ?4, 6)",
            (
                "frontier/meta/council_scoreboard",
                json!({
                    "seats": {
                        "model-a@auditor": {
                            "model": "model-a",
                            "role": "auditor",
                            "executed_slices": 4,
                            "yield_slices": 3,
                            "breakthrough_slices": 1,
                            "rejected_contradicts_evidence": 0,
                            "misdirection_slices": 0
                        }
                    }
                })
                .to_string(),
                "council",
                "2026-12-18T00:00:05Z",
            ),
        )
        .unwrap();
    }

    let store = FactStore::open_in_memory().unwrap();
    let hrep = harvest_from_m14_blackboard(
        &store,
        &m14_db,
        &M14HarvestOptions {
            target_vault: "engagement/run1".to_owned(),
            subject: "parser-svc".to_owned(),
            session_label: "run1".to_owned(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(hrep.evidence_facts_harvested, 1);
    assert_eq!(hrep.invariants_harvested, 1);
    assert_eq!(hrep.negative_boundaries_harvested, 1);
    assert_eq!(hrep.edges_harvested, 1);
    assert_eq!(hrep.aliases_harvested, 1);
    assert_eq!(hrep.council_seats_synced, 1);

    // Legacy experience_cards.jsonl import
    let cards = tmp.path().join("experience_cards.jsonl");
    std::fs::write(
        &cards,
        format!(
            "{}\n",
            json!({
                "id": "solve:demo-1",
                "source_code": "demo-1",
                "kind": "runtime",
                "title": "Deserialization edge case",
                "tags": ["parser", "serialization"],
                "summary": "Custom header bypasses strict mode.",
                "verified_facts": ["Header X triggers fallback path"],
                "verified_flags_count": 1
            })
        ),
    )
    .unwrap();
    let lrep = import_experience_cards_jsonl(&store, &cards, "domain/general", Visibility::Private)
        .unwrap();
    assert_eq!(lrep.imported, 1);

    // Markdown frontmatter note import
    let md = tmp.path().join("note.md");
    std::fs::write(
        &md,
        "---\ntitle: WAL checkpoint latency\nkind: observation\nvault: domain/db\nsurface: pg::wal::checkpoint\ntags: [pg, wal]\n---\nP99 latency rises under small max_wal_size.\n\n```sql\nSHOW max_wal_size;\n```\n",
    )
    .unwrap();
    let md_id = import_markdown_note(&store, &md, "global").unwrap();
    let loaded_md = store.get_fact(&md_id).unwrap();
    assert_eq!(loaded_md.vault, "domain/db");
    assert_eq!(loaded_md.excerpt.as_deref(), Some("SHOW max_wal_size;"));
}

#[tokio::test]
async fn git_remote_sync_pushes_and_pulls_pack_via_local_bare_repo_and_ui_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let bare_repo = tmp.path().join("facts-remote.git");
    let init = std::process::Command::new("git")
        .args(["init", "--bare"])
        .arg(&bare_repo)
        .output()
        .expect("git init --bare");
    assert!(
        init.status.success(),
        "git init --bare failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let src = FactStore::open_in_memory().unwrap();
    let (f1, _) = src
        .record_fact(make_fact(
            "domain/os",
            Visibility::Shareable,
            FactKind::Mechanism,
            "IPC handle table growth invariant",
            "Handle slots grow geometrically with power-of-two pages.",
            "kernel::ipc::HandleTable",
        ))
        .unwrap();
    let (f2, _) = src
        .record_fact(make_fact(
            "domain/os",
            Visibility::Shareable,
            FactKind::Observation,
            "Slot reuse FIFO ordering",
            "Freed slots recycle after grace epoch.",
            "kernel::ipc::FreeList",
        ))
        .unwrap();
    src.add_edge(NewEdgeInput {
        vault: "domain/os".to_owned(),
        from_kind: NodeKind::Fact,
        from_id: f1.id.clone(),
        to_kind: NodeKind::Fact,
        to_id: f2.id.clone(),
        relation_kind: RelationKind::Enables,
        fidelity: EdgeFidelity::Direct,
        group_key: Some("ipc-chain".to_owned()),
        evidence_id: None,
        constraint_keys: vec![],
        status: EdgeStatus::Active,
        note: "growth precedes reuse".to_owned(),
        properties: BTreeMap::new(),
        origin_key: "alice".to_owned(),
    })
    .unwrap();

    // Verify ui_snapshot exposes stats, facts, edges, and curations cleanly
    let snap = src.ui_snapshot(50).unwrap();
    assert_eq!(snap.stats.total_facts, 2);
    assert_eq!(snap.facts.len(), 2);
    assert_eq!(snap.edges.len(), 1);
    assert_eq!(snap.edges[0].group_key.as_deref(), Some("ipc-chain"));

    // Export deterministic Dir pack and push via GitRemoteSync to local bare repo
    let pack_out = tmp.path().join("pack_dir");
    export_pack(
        &src,
        &pack_out,
        &ExportOptions {
            vaults: vec!["domain/os".to_owned()],
            format: PackFormat::Dir,
            ..Default::default()
        },
        &DefaultPackRedactor::strict(),
    )
    .unwrap();

    let sync = GitRemoteSync::default();
    let target = RemoteTarget {
        name: "origin".to_owned(),
        endpoint: bare_repo.to_string_lossy().into_owned(),
        namespace: Some("team/os-research".to_owned()),
    };
    let push_rec = sync.push_pack(&pack_out, &target).await.unwrap();
    assert!(push_rec.remote_ref.contains("packs/team/os-research"));
    assert!(push_rec.uploaded_bytes > 0);

    // Pull back from the bare repo into a fresh store
    let pulled_dir = tmp.path().join("pulled_pack");
    let pull_rec = sync.pull_pack(&target, None, &pulled_dir).await.unwrap();
    assert_eq!(pull_rec.records_fetched, 2);

    let dst = FactStore::open_in_memory().unwrap();
    let imp = import_pack(&dst, &pulled_dir, &ImportOptions::default()).unwrap();
    assert_eq!(imp.facts_inserted, 2);
    assert_eq!(imp.edges_inserted, 1);
}
