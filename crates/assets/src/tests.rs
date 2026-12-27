use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use serde_json::json;
use tempfile::TempDir;

use crate::error::AssetError;
use crate::model::{
    AssetGraphDirection, AssetGraphQuery, AssetKind, AssetMatrixQuery, AssetPathQuery, AssetQuery,
    AssetScope, AssetSpacePaths, AssetStoreConfig, LinkAssetInput, LinkState, NewAssetInput,
    Sensitivity, StorageMode, UpdateAssetInput,
};
use crate::store::AssetStore;

fn env_s(s: &str) -> &OsStr {
    OsStr::new(s)
}

#[test]
fn scope_paths_resolve_three_layers_and_reject_traversal() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("qioqio_home");
    let proj_root = tmp.path().join("repo");
    let sess_dir = tmp.path().join("sess");
    fs::create_dir_all(&proj_root).unwrap();

    // Default resolution without env overrides
    let paths = AssetSpacePaths::resolve_with(
        Some(&proj_root),
        None,
        Some(&sess_dir),
        None,
        None,
        None,
        Some(home.as_os_str()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(paths.global_dir, home.join("assets"));
    assert_eq!(paths.project_dir, Some(proj_root.join(".qioqio/assets")));
    assert_eq!(paths.session_dir, Some(sess_dir.join("assets")));

    // Local project_root stays pinned to `<project_root>/.qioqio/assets` even before `.qioqio/` exists
    // so creating `.qioqio/sessions/...` on the first turn never causes path drift.
    let paths_local_pid = AssetSpacePaths::resolve_with(
        Some(&proj_root),
        Some("proj-alpha"),
        None,
        None,
        None,
        None,
        Some(home.as_os_str()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        paths_local_pid.project_dir,
        Some(proj_root.join(".qioqio/assets"))
    );

    // Remote / rootless projects fall back to `$QIOQIO_HOME/projects/<project_id>/assets`.
    let paths_pid = AssetSpacePaths::resolve_with(
        None,
        Some("proj-alpha"),
        None,
        None,
        None,
        None,
        Some(home.as_os_str()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        paths_pid.project_dir,
        Some(home.join("projects/proj-alpha/assets"))
    );

    // Explicit env overrides take precedence
    let paths_env = AssetSpacePaths::resolve_with(
        Some(&proj_root),
        Some("proj-alpha"),
        Some(&sess_dir),
        Some(env_s("/override/global")),
        Some(env_s("/override/project")),
        Some(env_s("/override/session")),
        Some(home.as_os_str()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(paths_env.global_dir, PathBuf::from("/override/global"));
    assert_eq!(
        paths_env.project_dir,
        Some(PathBuf::from("/override/project"))
    );
    assert_eq!(
        paths_env.session_dir,
        Some(PathBuf::from("/override/session"))
    );

    // Traversal in project_id is rejected
    let err = AssetSpacePaths::resolve_with(
        None,
        Some("../escape"),
        None,
        None,
        None,
        None,
        Some(home.as_os_str()),
        None,
        None,
    )
    .unwrap_err();
    assert!(matches!(err, AssetError::InvalidPath(_)));
}

#[test]
fn three_layer_stores_are_physically_isolated() {
    let tmp = TempDir::new().unwrap();
    let global = AssetStore::open(tmp.path().join("global"), AssetScope::Global).unwrap();
    let project = AssetStore::open(tmp.path().join("project"), AssetScope::Project).unwrap();
    let session = AssetStore::open(tmp.path().join("session"), AssetScope::Session).unwrap();

    let s_rec = session
        .put(NewAssetInput::inline(
            AssetKind::Note,
            "session-only-note",
            "ephemeral session observation",
        ))
        .unwrap();

    assert!(session.get(&s_rec.id).is_ok());
    assert!(matches!(project.get(&s_rec.id), Err(AssetError::NotFound(_))));
    assert!(matches!(global.get(&s_rec.id), Err(AssetError::NotFound(_))));
    assert!(project.list(None, None, 50).unwrap().is_empty());
    assert!(global.list(None, None, 50).unwrap().is_empty());
}

#[test]
fn managed_blob_deduplication_size_limit_and_refcounted_delete() {
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    let store = AssetStore::open_with_config(
        &store_dir,
        AssetScope::Session,
        AssetStoreConfig {
            max_blob_bytes: 1024,
            allowed_external_roots: None,
        },
    )
    .unwrap();

    let payload = b"identical-binary-content-1234567890".to_vec();
    let src_file = tmp.path().join("sample.bin");
    fs::write(&src_file, &payload).unwrap();

    let a1 = store
        .put(NewAssetInput::managed_blob_bytes(
            AssetKind::File,
            "blob-from-bytes",
            payload.clone(),
        ))
        .unwrap();
    let a2 = store
        .put(NewAssetInput::managed_blob_file(
            AssetKind::File,
            "blob-from-file",
            &src_file,
        ))
        .unwrap();

    assert_eq!(a1.blob_sha256, a2.blob_sha256);
    assert_eq!(a1.size_bytes, payload.len() as u64);
    let p1 = a1.resolved_local_path(&store_dir).unwrap();
    let p2 = a2.resolved_local_path(&store_dir).unwrap();
    assert_eq!(p1, p2);
    assert!(p1.is_file());
    assert_eq!(fs::read(&p1).unwrap(), payload);

    // Deleting a1 must retain the deduplicated blob because a2 still references it
    store.delete(&a1.id).unwrap();
    assert!(p1.is_file());

    // Deleting a2 removes the now-unreferenced blob
    store.delete(&a2.id).unwrap();
    assert!(!p1.exists());

    // Oversized blob is rejected cleanly without stray temp files
    let too_big = vec![0x41u8; 1025];
    let err = store
        .put(NewAssetInput::managed_blob_bytes(
            AssetKind::File,
            "too-big",
            too_big,
        ))
        .unwrap_err();
    assert!(matches!(
        err,
        AssetError::SizeLimitExceeded {
            size_bytes: 1025,
            max_bytes: 1024
        }
    ));
    let tmp_leftovers: Vec<_> = fs::read_dir(store_dir.join("blobs"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(tmp_leftovers.is_empty());
}

#[test]
fn resolved_local_path_covers_all_storage_modes() {
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    let store = AssetStore::open(&store_dir, AssetScope::Project).unwrap();

    let ext_file = tmp.path().join("diagram.png");
    fs::write(&ext_file, b"png-bytes").unwrap();

    let inline = store
        .put(NewAssetInput::inline(
            AssetKind::Snippet,
            "inline-snippet",
            "fn main() {}",
        ))
        .unwrap();
    assert_eq!(inline.resolved_local_path(&store_dir), None);

    let ext = store
        .put(NewAssetInput::external_ref(
            AssetKind::Image,
            "external-image",
            &ext_file,
        ))
        .unwrap();
    assert_eq!(
        ext.resolved_local_path(&store_dir),
        Some(fs::canonicalize(&ext_file).unwrap())
    );

    let blob = store
        .put(NewAssetInput::managed_blob_bytes(
            AssetKind::Document,
            "doc-blob",
            b"hello".to_vec(),
        ))
        .unwrap();
    let sha = blob.blob_sha256.as_deref().unwrap();
    assert_eq!(
        blob.resolved_local_path(&store_dir),
        Some(store_dir.join("blobs").join(&sha[..2]).join(sha))
    );
}

#[test]
fn fts5_indexes_title_summary_tags_inline_attrs_and_syncs_updates_deletes() {
    let tmp = TempDir::new().unwrap();
    let store = AssetStore::open(tmp.path().join("store"), AssetScope::Project).unwrap();

    let mut attrs = BTreeMap::new();
    attrs.insert("endpoint".to_owned(), json!("/api/v2/orders"));
    attrs.insert("owner".to_owned(), json!("checkout_service"));

    let mut input = NewAssetInput::inline(
        AssetKind::Document,
        "Order Gateway Spec",
        "Handles idempotent payment confirmation and 异步回调重试逻辑.",
    );
    input.summary = "Canonical gateway contract for order::submit".to_owned();
    input.tags = vec!["http-api".to_owned(), "payments".to_owned()];
    input.attrs_json = attrs;

    let created = store.put(input).unwrap();

    let search_q = |q: &str| {
        store
            .search(&AssetQuery {
                query: q.to_owned(),
                ..Default::default()
            })
            .unwrap()
    };

    // Title, summary, tags, inline_text (incl CJK), attrs_json, and sub-segments all match
    assert_eq!(search_q("Gateway").len(), 1);
    assert_eq!(search_q("order::submit").len(), 1);
    assert_eq!(search_q("http-api").len(), 1);
    assert_eq!(search_q("idempotent").len(), 1);
    assert_eq!(search_q("异步回调").len(), 1);
    assert_eq!(search_q("/api/v2/orders").len(), 1);
    assert_eq!(search_q("checkout_service").len(), 1);

    // Tag filter + kind filter
    let tagged = store
        .search(&AssetQuery {
            query: String::new(),
            kind: Some(AssetKind::Document),
            tags: vec!["PAYMENTS".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tagged.len(), 1);
    assert_eq!(tagged[0].id, created.id);

    // Update replaces FTS5 tokens cleanly
    let mut new_attrs = BTreeMap::new();
    new_attrs.insert("endpoint".to_owned(), json!("/api/v3/invoices"));
    store
        .update(UpdateAssetInput {
            id: created.id.clone(),
            title: Some("Invoice Ledger Spec".to_owned()),
            summary: Some("Updated billing contract".to_owned()),
            inline_text: Some(Some("Supports batch reconciliation.".to_owned())),
            attrs_json: Some(new_attrs),
            tags: Some(vec!["billing".to_owned()]),
            ..Default::default()
        })
        .unwrap();

    assert!(search_q("Gateway").is_empty());
    assert!(search_q("idempotent").is_empty());
    assert!(search_q("orders").is_empty());
    assert_eq!(search_q("Invoice").len(), 1);
    assert_eq!(search_q("reconciliation").len(), 1);
    assert_eq!(search_q("invoices").len(), 1);
    assert_eq!(search_q("billing").len(), 1);

    // rebuild_fts preserves searchable entries
    let rebuilt = store.rebuild_fts().unwrap();
    assert_eq!(rebuilt, 1);
    assert_eq!(search_q("Invoice").len(), 1);

    // Delete removes FTS5 entries
    store.delete(&created.id).unwrap();
    assert!(search_q("Invoice").is_empty());
}

#[test]
fn link_upsert_detail_and_matrix_with_missing_pairs() {
    let tmp = TempDir::new().unwrap();
    let store = AssetStore::open(tmp.path().join("store"), AssetScope::Session).unwrap();

    let e1 = store
        .put(NewAssetInput::inline(
            AssetKind::Entity,
            "Service-A",
            "entity A",
        ))
        .unwrap();
    let e2 = store
        .put(NewAssetInput::inline(
            AssetKind::Entity,
            "Service-B",
            "entity B",
        ))
        .unwrap();
    let doc1 = store
        .put(NewAssetInput::inline(
            AssetKind::Document,
            "Spec-1",
            "spec 1",
        ))
        .unwrap();
    let doc2 = store
        .put(NewAssetInput::inline(
            AssetKind::Document,
            "Spec-2",
            "spec 2",
        ))
        .unwrap();
    let ev = store
        .put(NewAssetInput::inline(
            AssetKind::Note,
            "Verification Note",
            "checked OK",
        ))
        .unwrap();

    let l1 = store
        .link(LinkAssetInput {
            src_id: e1.id.clone(),
            rel: "implements".to_owned(),
            dst_id: doc1.id.clone(),
            state: LinkState::Untested,
            evidence_asset_id: None,
            note: "initial discovery".to_owned(),
        })
        .unwrap();

    // Upsert on same (src_id, rel, dst_id) updates state & note in place keeping same link id
    let l1_updated = store
        .link(LinkAssetInput {
            src_id: e1.id.clone(),
            rel: "implements".to_owned(),
            dst_id: doc1.id.clone(),
            state: LinkState::Verified,
            evidence_asset_id: Some(ev.id.clone()),
            note: "verified with test output".to_owned(),
        })
        .unwrap();
    assert_eq!(l1.id, l1_updated.id);
    assert_eq!(l1_updated.state, LinkState::Verified);
    assert_eq!(l1_updated.evidence_asset_id.as_deref(), Some(ev.id.as_str()));

    store
        .link(LinkAssetInput {
            src_id: e2.id.clone(),
            rel: "implements".to_owned(),
            dst_id: doc2.id.clone(),
            state: LinkState::Failed,
            evidence_asset_id: None,
            note: "mismatch".to_owned(),
        })
        .unwrap();

    // Detail view checks inbound & outbound links
    let e1_detail = store.get_detail(&e1.id).unwrap();
    assert_eq!(e1_detail.outbound_links.len(), 1);
    assert!(e1_detail.inbound_links.is_empty());
    let doc1_detail = store.get_detail(&doc1.id).unwrap();
    assert!(doc1_detail.outbound_links.is_empty());
    assert_eq!(doc1_detail.inbound_links.len(), 1);

    // Matrix query with summary & unlinked pairs
    let matrix = store
        .matrix(&AssetMatrixQuery {
            src_kind: Some(AssetKind::Entity),
            dst_kind: Some(AssetKind::Document),
            rel: Some("implements".to_owned()),
            state: None,
            include_unlinked_pairs: true,
        })
        .unwrap();

    assert_eq!(matrix.rows.len(), 2);
    assert_eq!(matrix.summary.total_links, 2);
    assert_eq!(matrix.summary.verified, 1);
    assert_eq!(matrix.summary.failed, 1);
    assert_eq!(matrix.summary.discovered, 0);
    assert_eq!(matrix.summary.untested, 0);
    assert_eq!(matrix.summary.obsolete, 0);

    // 2 entities x 2 documents = 4 pairs; 2 are linked, so 2 missing pairs: (e1, doc2), (e2, doc1)
    assert_eq!(matrix.missing_pairs.len(), 2);
    assert!(matrix
        .missing_pairs
        .iter()
        .any(|p| p.src_id == e1.id && p.dst_id == doc2.id));
    assert!(matrix
        .missing_pairs
        .iter()
        .any(|p| p.src_id == e2.id && p.dst_id == doc1.id));

    // State filter narrows rows
    let verified_only = store
        .matrix(&AssetMatrixQuery {
            src_kind: Some(AssetKind::Entity),
            dst_kind: Some(AssetKind::Document),
            rel: Some("implements".to_owned()),
            state: Some(LinkState::Verified),
            include_unlinked_pairs: false,
        })
        .unwrap();
    assert_eq!(verified_only.rows.len(), 1);
    assert_eq!(verified_only.rows[0].src_id, e1.id);
    assert!(verified_only.missing_pairs.is_empty());
}

#[test]
fn hard_rust_gate_blocks_secret_promotion_and_fact_cloud_export() {
    let tmp = TempDir::new().unwrap();
    let sess_dir = tmp.path().join("session");
    let proj_dir = tmp.path().join("project");
    let glob_dir = tmp.path().join("global");

    let session = AssetStore::open(&sess_dir, AssetScope::Session).unwrap();
    let project = AssetStore::open(&proj_dir, AssetScope::Project).unwrap();
    let global = AssetStore::open(&glob_dir, AssetScope::Global).unwrap();

    // Session may store secret assets
    let mut secret_input = NewAssetInput::managed_blob_bytes(
        AssetKind::File,
        "ephemeral-session-token",
        b"SECRET_MATERIAL_DO_NOT_PROMOTE".to_vec(),
    );
    secret_input.sensitivity = Sensitivity::Secret;
    let secret_asset = session.put(secret_input).unwrap();
    assert_eq!(secret_asset.sensitivity, Sensitivity::Secret);

    // Promote Session -> Project MUST fail with SecretPromotionForbidden before touching project DB/blobs
    let err_proj = session.promote_to(&secret_asset.id, &project).unwrap_err();
    assert!(matches!(
        err_proj,
        AssetError::SecretPromotionForbidden { ref asset_id, ref target }
            if asset_id == &secret_asset.id && target == "project"
    ));
    assert!(project.list(None, None, 50).unwrap().is_empty());
    assert_eq!(fs::read_dir(proj_dir.join("blobs")).unwrap().count(), 0);

    // Promote Session -> Global MUST fail
    let err_glob = session.promote_to(&secret_asset.id, &global).unwrap_err();
    assert!(matches!(
        err_glob,
        AssetError::SecretPromotionForbidden { ref asset_id, ref target }
            if asset_id == &secret_asset.id && target == "global"
    ));
    assert!(global.list(None, None, 50).unwrap().is_empty());

    // Export to Fact Cloud MUST fail
    let err_fc = session.export_for_fact_cloud(&secret_asset.id).unwrap_err();
    assert!(matches!(
        err_fc,
        AssetError::SecretPromotionForbidden { ref asset_id, ref target }
            if asset_id == &secret_asset.id && target == "fact_cloud"
    ));

    // Normal assets MAY be promoted Session -> Project -> Global and exported to Fact Cloud
    let mut normal_input = NewAssetInput::managed_blob_bytes(
        AssetKind::Document,
        "architecture-diagram",
        b"public-architecture-payload".to_vec(),
    );
    normal_input.summary = "Shareable diagram".to_owned();
    normal_input.tags = vec!["architecture".to_owned()];
    normal_input.sensitivity = Sensitivity::Normal;
    let normal_session = session.put(normal_input).unwrap();

    let promoted_proj = session.promote_to(&normal_session.id, &project).unwrap();
    assert_eq!(promoted_proj.scope, AssetScope::Project);
    assert_eq!(promoted_proj.blob_sha256, normal_session.blob_sha256);
    assert!(promoted_proj.resolved_local_path(&proj_dir).unwrap().is_file());

    let promoted_glob = project.promote_to(&promoted_proj.id, &global).unwrap();
    assert_eq!(promoted_glob.scope, AssetScope::Global);
    assert_eq!(promoted_glob.blob_sha256, normal_session.blob_sha256);
    assert!(promoted_glob.resolved_local_path(&glob_dir).unwrap().is_file());

    let exported = project.export_for_fact_cloud(&promoted_proj.id).unwrap();
    assert_eq!(exported.asset_id, promoted_proj.id);
    assert_eq!(exported.title, "architecture-diagram");
    assert_eq!(exported.blob_sha256, normal_session.blob_sha256);

    // Invalid downward/same-scope promotion is rejected
    let scope_err = global.promote_to(&promoted_glob.id, &project).unwrap_err();
    assert!(matches!(scope_err, AssetError::ScopeViolation(_)));
}

#[test]
fn external_ref_path_validation_and_allowed_roots() {
    let tmp = TempDir::new().unwrap();
    let allowed = tmp.path().join("allowed");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let ok_file = allowed.join("report.md");
    let outside_file = outside.join("secret.txt");
    fs::write(&ok_file, "ok").unwrap();
    fs::write(&outside_file, "nope").unwrap();

    let store = AssetStore::open_with_config(
        tmp.path().join("store"),
        AssetScope::Project,
        AssetStoreConfig {
            max_blob_bytes: 1024 * 1024,
            allowed_external_roots: Some(vec![allowed.clone()]),
        },
    )
    .unwrap();

    // Allowed existing file passes & canonicalizes
    let rec = store
        .put(NewAssetInput::external_ref(
            AssetKind::Document,
            "allowed-doc",
            &ok_file,
        ))
        .unwrap();
    assert_eq!(rec.storage_mode, StorageMode::ExternalRef);
    assert_eq!(
        rec.external_path.as_deref(),
        Some(fs::canonicalize(&ok_file).unwrap().to_string_lossy().as_ref())
    );

    // Allowed non-existent tail without '..' passes
    let future_file = allowed.join("subdir/future.txt");
    let rec_future = store
        .put(NewAssetInput::external_ref(
            AssetKind::File,
            "future-doc",
            &future_file,
        ))
        .unwrap();
    assert!(rec_future.external_path.is_some());

    // NUL byte rejected
    let nul_err = store
        .put(NewAssetInput::external_ref(
            AssetKind::File,
            "nul-path",
            PathBuf::from(format!("{}/bad\0file.txt", allowed.display())),
        ))
        .unwrap_err();
    assert!(matches!(nul_err, AssetError::InvalidPath(_)));

    // Unresolvable '..' traversal in non-existent tail rejected
    let trav_err = store
        .put(NewAssetInput::external_ref(
            AssetKind::File,
            "traversal-path",
            allowed.join("missing_dir/../outside/escape.txt"),
        ))
        .unwrap_err();
    assert!(matches!(trav_err, AssetError::InvalidPath(_)));

    // Outside allowed_external_roots rejected
    let out_err = store
        .put(NewAssetInput::external_ref(
            AssetKind::File,
            "outside-file",
            &outside_file,
        ))
        .unwrap_err();
    assert!(matches!(out_err, AssetError::InvalidPath(_)));
}

#[test]
fn sqlite_wal_concurrent_multithread_reads_and_writes() {
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("concurrent_store");
    let init_store = AssetStore::open(&store_dir, AssetScope::Project).unwrap();

    // Seed an anchor asset for concurrent linking + searching
    let anchor = init_store
        .put(NewAssetInput::inline(
            AssetKind::Entity,
            "shared-anchor",
            "anchor node",
        ))
        .unwrap();
    drop(init_store);

    let threads = 6;
    let items_per_thread = 12;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::with_capacity(threads);

    for tid in 0..threads {
        let dir = store_dir.clone();
        let anchor_id = anchor.id.clone();
        let bar = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            // Open an independent AssetStore connection per thread to exercise SQLite WAL + busy_timeout
            let store = AssetStore::open(&dir, AssetScope::Project).unwrap();
            bar.wait();

            for i in 0..items_per_thread {
                let mut input = NewAssetInput::managed_blob_bytes(
                    AssetKind::Document,
                    format!("worker-{tid}-asset-{i}"),
                    format!("payload-{tid}-{i}").into_bytes(),
                );
                input.tags = vec![format!("worker_{tid}"), "concurrent".to_owned()];
                let created = store.put(input).unwrap();

                store
                    .link(LinkAssetInput {
                        src_id: created.id.clone(),
                        rel: "references".to_owned(),
                        dst_id: anchor_id.clone(),
                        state: LinkState::Verified,
                        evidence_asset_id: None,
                        note: format!("thread {tid} step {i}"),
                    })
                    .unwrap();

                let hits = store
                    .search(&AssetQuery {
                        query: format!("worker-{tid}"),
                        limit: 20,
                        ..Default::default()
                    })
                    .unwrap();
                assert!(!hits.is_empty());
            }
        }));
    }

    for h in handles {
        h.join().expect("worker thread must not panic");
    }

    let verifier = AssetStore::open(&store_dir, AssetScope::Project).unwrap();
    let all = verifier.list(None, None, 200).unwrap();
    assert_eq!(all.len(), 1 + threads * items_per_thread);

    let matrix = verifier
        .matrix(&AssetMatrixQuery {
            src_kind: Some(AssetKind::Document),
            dst_kind: Some(AssetKind::Entity),
            rel: Some("references".to_owned()),
            state: None,
            include_unlinked_pairs: false,
        })
        .unwrap();
    assert_eq!(matrix.summary.total_links, threads * items_per_thread);
    assert_eq!(matrix.summary.verified, threads * items_per_thread);
}

#[test]
fn update_forbids_downgrading_secret_to_normal() {
    let tmp = TempDir::new().unwrap();
    let sess = AssetStore::open(tmp.path().join("session"), AssetScope::Session).unwrap();
    let proj = AssetStore::open(tmp.path().join("project"), AssetScope::Project).unwrap();

    let mut input = NewAssetInput::inline(AssetKind::Note, "api-key", "SECRET_TOKEN_VALUE_123");
    input.sensitivity = Sensitivity::Secret;
    let secret = sess.put(input).unwrap();
    assert_eq!(secret.sensitivity, Sensitivity::Secret);

    // Downgrading Secret -> Normal via update must fail with SecretPromotionForbidden.
    let err = sess
        .update(UpdateAssetInput {
            id: secret.id.clone(),
            sensitivity: Some(Sensitivity::Normal),
            ..Default::default()
        })
        .unwrap_err();
    assert!(
        matches!(err, AssetError::SecretPromotionForbidden { ref target, .. } if target == "normal"),
        "expected SecretPromotionForbidden for downgrade, got {err:?}"
    );

    // Sensitivity remains Secret and cross-scope promotion / Fact Cloud export stay blocked.
    let reloaded = sess.get(&secret.id).unwrap();
    assert_eq!(reloaded.sensitivity, Sensitivity::Secret);
    assert!(matches!(
        sess.promote_to(&secret.id, &proj),
        Err(AssetError::SecretPromotionForbidden { .. })
    ));
    assert!(matches!(
        sess.export_for_fact_cloud(&secret.id),
        Err(AssetError::SecretPromotionForbidden { .. })
    ));
}

#[test]
fn graph_subgraph_and_shortest_path_handle_multihop_cycles_and_filters() {
    let store = AssetStore::open_in_memory(AssetScope::Session).unwrap();
    let a = store
        .put(NewAssetInput::inline(AssetKind::Entity, "Node A", "entry"))
        .unwrap();
    let b = store
        .put(NewAssetInput::inline(AssetKind::Entity, "Node B", "mid-1"))
        .unwrap();
    let c = store
        .put(NewAssetInput::inline(AssetKind::Entity, "Node C", "mid-2"))
        .unwrap();
    let d = store
        .put(NewAssetInput::inline(AssetKind::Entity, "Node D", "target"))
        .unwrap();

    // A -> B (verified) -> C (discovered) -> D (verified)
    // Plus a failed shortcut A -> D (failed) and cycle C -> A (obsolete)
    store
        .link(LinkAssetInput {
            src_id: a.id.clone(),
            rel: "connects_to".to_owned(),
            dst_id: b.id.clone(),
            state: LinkState::Verified,
            evidence_asset_id: None,
            note: "hop 1".to_owned(),
        })
        .unwrap();
    store
        .link(LinkAssetInput {
            src_id: b.id.clone(),
            rel: "routes_to".to_owned(),
            dst_id: c.id.clone(),
            state: LinkState::Discovered,
            evidence_asset_id: None,
            note: "hop 2".to_owned(),
        })
        .unwrap();
    store
        .link(LinkAssetInput {
            src_id: c.id.clone(),
            rel: "accesses".to_owned(),
            dst_id: d.id.clone(),
            state: LinkState::Verified,
            evidence_asset_id: None,
            note: "hop 3".to_owned(),
        })
        .unwrap();
    store
        .link(LinkAssetInput {
            src_id: a.id.clone(),
            rel: "direct_shortcut".to_owned(),
            dst_id: d.id.clone(),
            state: LinkState::Failed,
            evidence_asset_id: None,
            note: "blocked".to_owned(),
        })
        .unwrap();
    store
        .link(LinkAssetInput {
            src_id: c.id.clone(),
            rel: "loops_back".to_owned(),
            dst_id: a.id.clone(),
            state: LinkState::Obsolete,
            evidence_asset_id: None,
            note: "cycle".to_owned(),
        })
        .unwrap();

    // 1. Rooted subgraph excluding Failed/Obsolete respects max_depth and detects truncation.
    let sub = store
        .graph(&AssetGraphQuery {
            root_id: Some(a.id.clone()),
            direction: AssetGraphDirection::Outbound,
            max_depth: 2,
            max_nodes: 16,
            exclude_states: vec![LinkState::Failed, LinkState::Obsolete],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(sub.root_id.as_deref(), Some(a.id.as_str()));
    let ids: Vec<&str> = sub.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, vec![a.id.as_str(), b.id.as_str(), c.id.as_str()]);
    assert!(sub.truncated, "depth 2 stops before Node D");
    assert_eq!(sub.edges.len(), 2);

    // 2. Full-store topology assigns topological layer depths cleanly.
    let full = store
        .graph(&AssetGraphQuery {
            exclude_states: vec![LinkState::Failed, LinkState::Obsolete],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(full.nodes.len(), 4);
    assert_eq!(full.edges.len(), 3);
    assert!(!full.truncated);
    assert_eq!(full.nodes[0].id, a.id);
    assert_eq!(full.nodes[0].depth, 0);
    assert_eq!(full.nodes[3].id, d.id);
    assert_eq!(full.nodes[3].depth, 3);

    // 3. Shortest path excluding Failed/Obsolete traverses A -> B -> C -> D (3 hops).
    let mut pq = AssetPathQuery::new(&a.id, &d.id);
    pq.exclude_states = vec![LinkState::Failed, LinkState::Obsolete];
    let path = store.shortest_path(&pq).unwrap();
    assert!(path.found);
    assert_eq!(path.hop_count, 3);
    let path_ids: Vec<&str> = path.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(
        path_ids,
        vec![a.id.as_str(), b.id.as_str(), c.id.as_str(), d.id.as_str()]
    );
    assert_eq!(path.steps[0].rel, "connects_to");
    assert_eq!(path.steps[1].rel, "routes_to");
    assert_eq!(path.steps[2].rel, "accesses");

    // 4. Shortest path without state exclusions takes 1-hop direct edge A -> D.
    let direct = store.shortest_path(&AssetPathQuery::new(&a.id, &d.id)).unwrap();
    assert!(direct.found);
    assert_eq!(direct.hop_count, 1);
    assert_eq!(direct.steps[0].rel, "direct_shortcut");

    // 5. Reverse direction D -> A with Outbound only and Obsolete excluded is unreachable.
    let mut rev = AssetPathQuery::new(&d.id, &a.id);
    rev.exclude_states = vec![LinkState::Obsolete];
    let unreach = store.shortest_path(&rev).unwrap();
    assert!(!unreach.found);
    assert!(unreach.steps.is_empty());
}

#[test]
fn concurrent_cold_open_delete_link_tag_sql_and_graph_edge_cases() {
    use std::sync::{Arc, Barrier};

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("cold-concurrent");
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::new();
    for idx in 0..8 {
        let b = Arc::clone(&barrier);
        let d = dir.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            let st = AssetStore::open(&d, AssetScope::Session).expect("cold concurrent open");
            st.put(NewAssetInput::inline(
                AssetKind::Note,
                format!("cold-{idx}"),
                format!("payload-{idx}"),
            ))
            .expect("concurrent put");
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }

    let store = AssetStore::open(&dir, AssetScope::Session).unwrap();
    assert_eq!(store.list(None, None, 20).unwrap().len(), 8);

    // SQL tag filtering works even when target tag is older than `limit * 4` recent rows.
    let mut tagged = NewAssetInput::inline(AssetKind::Entity, "Rare Tagged Root", "root");
    tagged.tags = vec!["needle-tag".to_owned()];
    let root = store.put(tagged).unwrap();
    for i in 0..12 {
        store
            .put(NewAssetInput::inline(
                AssetKind::Note,
                format!("filler-{i}"),
                "noise",
            ))
            .unwrap();
    }
    let found_tagged = store
        .search(&AssetQuery {
            query: String::new(),
            tags: vec!["needle-tag".to_owned()],
            limit: 2,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(found_tagged.len(), 1);
    assert_eq!(found_tagged[0].id, root.id);

    // Self-loop on root does not push root below depth 0; kind-mismatched neighbor does not falsely set truncated.
    let doc_neighbor = store
        .put(NewAssetInput::inline(AssetKind::Document, "Doc Leaf", "doc"))
        .unwrap();
    let self_link = store
        .link(LinkAssetInput {
            src_id: root.id.clone(),
            rel: "self_ref".to_owned(),
            dst_id: root.id.clone(),
            state: LinkState::Verified,
            evidence_asset_id: None,
            note: String::new(),
        })
        .unwrap();
    store
        .link(LinkAssetInput {
            src_id: root.id.clone(),
            rel: "documented_by".to_owned(),
            dst_id: doc_neighbor.id.clone(),
            state: LinkState::Verified,
            evidence_asset_id: None,
            note: String::new(),
        })
        .unwrap();
    let g = store
        .graph(&AssetGraphQuery {
            root_id: Some(root.id.clone()),
            kind: Some(AssetKind::Entity),
            max_depth: 1,
            max_nodes: 1,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(g.nodes.len(), 1);
    assert!(!g.truncated, "kind-mismatched neighbor must not trigger false truncation");

    // delete_link removes only the targeted link.
    store.delete_link(&self_link.id).unwrap();
    assert!(matches!(
        store.delete_link(&self_link.id),
        Err(AssetError::NotFound(_))
    ));
}

#[test]
fn short_uuid_prefix_resolves_get_detail_and_link() {
    let tmp = TempDir::new().unwrap();
    let store = AssetStore::open(tmp.path().join("assets"), AssetScope::Session).unwrap();
    let a = store
        .put(NewAssetInput::inline(AssetKind::Note, "Node A", "body a"))
        .unwrap();
    let b = store
        .put(NewAssetInput::inline(AssetKind::Note, "Node B", "body b"))
        .unwrap();
    let prefix_a = &a.id[..8];
    let prefix_b = &b.id[..8];

    assert_eq!(store.get(prefix_a).unwrap().id, a.id);
    assert_eq!(store.get_detail(prefix_a).unwrap().asset.id, a.id);
    let link = store
        .link(LinkAssetInput {
            src_id: prefix_a.to_owned(),
            rel: "routes_to".to_owned(),
            dst_id: prefix_b.to_owned(),
            state: LinkState::Verified,
            evidence_asset_id: None,
            note: String::new(),
        })
        .unwrap();
    assert_eq!(link.src_id, a.id);
    assert_eq!(link.dst_id, b.id);
    assert_eq!(store.links(prefix_a).unwrap().len(), 1);
}
