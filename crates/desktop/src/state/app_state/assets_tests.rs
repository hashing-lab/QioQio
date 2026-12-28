use std::sync::Arc;

use super::*;
use crate::domain::ContextChipKind;
use crate::infra::logging::TracingRingBuffer;
use qioqio_assets::{LinkAssetInput, LinkState};

fn test_store(temp: &tempfile::TempDir) -> DesktopStore {
    let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
    let cfg_path = temp.path().join("desktop.toml");
    let db_path = temp.path().join("desktop.db");
    let mut store = DesktopStore::bootstrap(rt, cfg_path, db_path, true, TracingRingBuffer::new());
    store.assets.global_dir_override = Some(temp.path().join("assets-global"));
    store.assets.project_dir_override = Some(temp.path().join("assets-project"));
    store.assets.session_dir_override = Some(temp.path().join("assets-session"));
    store
}

#[test]
fn three_layer_dir_overrides_and_default_resolution() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);

    assert_eq!(
        store.resolved_asset_dir(AssetScope::Global),
        Some(temp.path().join("assets-global"))
    );
    assert_eq!(
        store.resolved_asset_dir(AssetScope::Project),
        Some(temp.path().join("assets-project"))
    );
    assert_eq!(
        store.resolved_asset_dir(AssetScope::Session),
        Some(temp.path().join("assets-session"))
    );

    // Clearing session override falls back to active thread's `<session_dir>/assets`
    store.assets.session_dir_override = None;
    let expected_session = store.active_thread_session_dir().map(|d| d.join("assets"));
    assert_eq!(store.resolved_asset_dir(AssetScope::Session), expected_session);
}

#[test]
fn refresh_search_filter_and_clickable_link_selection() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);

    let global_dir = store.resolved_asset_dir(AssetScope::Global).unwrap();
    let asset_store = AssetStore::open(&global_dir, AssetScope::Global).unwrap();

    let mut doc = NewAssetInput::inline(AssetKind::Document, "API Contract", "GET /v1/health");
    doc.tags = vec!["api".to_owned(), "spec".to_owned()];
    let doc_rec = asset_store.put(doc).unwrap();

    let note = NewAssetInput::inline(AssetKind::Note, "Followup Note", "Verify schema");
    let note_rec = asset_store.put(note).unwrap();

    asset_store
        .link(LinkAssetInput {
            src_id: doc_rec.id.clone(),
            rel: "documents".to_owned(),
            dst_id: note_rec.id.clone(),
            state: LinkState::Verified,
            evidence_asset_id: None,
            note: "linked".to_owned(),
        })
        .unwrap();

    store.open_assets_explorer(0.0);
    assert_eq!(store.primary_mode, PrimaryMode::Assets);
    assert_eq!(store.assets.items.len(), 2);

    // Kind filter
    store.set_assets_kind_filter(Some(AssetKind::Document));
    assert_eq!(store.assets.items.len(), 1);
    assert_eq!(store.assets.items[0].id, doc_rec.id);

    // Search filter
    store.set_assets_kind_filter(None);
    store.set_assets_search_query("Followup");
    assert_eq!(store.assets.items.len(), 1);
    assert_eq!(store.assets.items[0].id, note_rec.id);

    // Clear search & select document, then follow outbound link to note
    store.set_assets_search_query("");
    store.select_asset(Some(doc_rec.id.clone()));
    let detail = store.assets.selected_detail.as_ref().expect("doc detail");
    assert_eq!(detail.outbound_links.len(), 1);
    let linked_target = detail.outbound_links[0].dst_id.clone();
    store.select_asset(Some(linked_target.clone()));
    assert_eq!(store.assets.selected_asset_id.as_deref(), Some(linked_target.as_str()));
    assert_eq!(
        store.assets.selected_detail.as_ref().map(|d| d.asset.title.as_str()),
        Some("Followup Note")
    );

    store.close_assets_explorer();
    assert_eq!(store.primary_mode, PrimaryMode::Workspace);
}

#[test]
fn import_local_asset_managed_blob_and_external_ref() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);
    store.set_assets_scope(AssetScope::Session);

    let img_path = temp.path().join("diagram.png");
    std::fs::write(&img_path, b"\x89PNG\r\n\x1a\nfake-png").unwrap();
    let doc_path = temp.path().join("notes.md");
    std::fs::write(&doc_path, b"# Architecture Notes\nHello\n").unwrap();

    let blob_rec = store
        .import_local_asset(&img_path, StorageMode::ManagedBlob, Sensitivity::Normal)
        .expect("import managed_blob");
    assert_eq!(blob_rec.kind, AssetKind::Image);
    assert_eq!(blob_rec.storage_mode, StorageMode::ManagedBlob);
    assert_eq!(blob_rec.mime_type.as_deref(), Some("image/png"));
    let local_blob = store.selected_asset_local_path().expect("managed blob local path");
    assert!(local_blob.is_file());
    assert_ne!(local_blob, img_path);

    let ext_rec = store
        .import_local_asset(&doc_path, StorageMode::ExternalRef, Sensitivity::Secret)
        .expect("import external_ref");
    assert_eq!(ext_rec.kind, AssetKind::Document);
    assert_eq!(ext_rec.storage_mode, StorageMode::ExternalRef);
    assert_eq!(ext_rec.sensitivity, Sensitivity::Secret);
    let local_ext = store.selected_asset_local_path().expect("external_ref local path");
    assert_eq!(local_ext, std::fs::canonicalize(&doc_path).unwrap());
}

#[test]
fn promote_selected_asset_blocks_secret_and_allows_normal() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);
    store.set_assets_scope(AssetScope::Session);

    let secret_file = temp.path().join("token.txt");
    std::fs::write(&secret_file, b"ephemeral-secret").unwrap();
    let secret_rec = store
        .import_local_asset(&secret_file, StorageMode::ManagedBlob, Sensitivity::Secret)
        .expect("import secret");

    let err = store
        .promote_selected_asset(AssetScope::Project)
        .expect_err("secret promotion must fail");
    assert!(err.contains("forbidden"));
    assert!(store.assets.last_error.as_deref().is_some_and(|e| e.contains("forbidden")));

    let proj_dir = store.resolved_asset_dir(AssetScope::Project).unwrap();
    assert!(
        !AssetSpacePaths::db_path(&proj_dir).exists(),
        "project DB must not even be created when secret promotion is blocked"
    );

    let normal_file = temp.path().join("report.md");
    std::fs::write(&normal_file, b"shareable finding").unwrap();
    let _normal_rec = store
        .import_local_asset(&normal_file, StorageMode::ManagedBlob, Sensitivity::Normal)
        .expect("import normal");

    let promoted = store
        .promote_selected_asset(AssetScope::Project)
        .expect("normal promotion succeeds");
    assert_eq!(promoted.scope, AssetScope::Project);
    assert_eq!(promoted.title, "report.md");
    assert!(store.assets.last_error.is_none());

    // Verify project store has promoted normal asset and NOT secret asset
    let proj_store = AssetStore::open(&proj_dir, AssetScope::Project).unwrap();
    let proj_items = proj_store.list(None, None, 20).unwrap();
    assert_eq!(proj_items.len(), 1);
    assert_eq!(proj_items[0].title, "report.md");
    assert!(proj_store.get(&secret_rec.id).is_err());
}

#[test]
fn active_composer_asset_candidates_aggregates_three_scopes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = test_store(&temp);

    let global_dir = store.resolved_asset_dir(AssetScope::Global).unwrap();
    let proj_dir = store.resolved_asset_dir(AssetScope::Project).unwrap();
    let sess_dir = store.resolved_asset_dir(AssetScope::Session).unwrap();

    AssetStore::open(&global_dir, AssetScope::Global)
        .unwrap()
        .put(NewAssetInput::inline(AssetKind::Note, "Global Guideline", "g"))
        .unwrap();
    AssetStore::open(&proj_dir, AssetScope::Project)
        .unwrap()
        .put(NewAssetInput::inline(AssetKind::Document, "Project Spec", "p"))
        .unwrap();
    AssetStore::open(&sess_dir, AssetScope::Session)
        .unwrap()
        .put(NewAssetInput::inline(AssetKind::Snippet, "Session Snippet", "s"))
        .unwrap();

    let candidates = store.active_composer_asset_candidates();
    assert_eq!(candidates.len(), 3);
    assert_eq!(candidates[0].0, AssetScope::Session);
    assert_eq!(candidates[0].1.title, "Session Snippet");
    assert_eq!(candidates[1].0, AssetScope::Project);
    assert_eq!(candidates[1].1.title, "Project Spec");
    assert_eq!(candidates[2].0, AssetScope::Global);
    assert_eq!(candidates[2].1.title, "Global Guideline");
}

#[test]
fn composer_asset_chip_attachment_and_submission_headers() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);
    store.set_assets_scope(AssetScope::Session);

    let img_path = temp.path().join("arch.png");
    std::fs::write(&img_path, b"\x89PNG\r\n\x1a\nfake").unwrap();
    let img_rec = store
        .import_local_asset(&img_path, StorageMode::ManagedBlob, Sensitivity::Normal)
        .expect("import image");
    let img_local = store.selected_asset_local_path();
    assert!(img_local.is_some());

    let doc_path = temp.path().join("design.md");
    std::fs::write(&doc_path, b"# Design\n").unwrap();
    let doc_rec = store
        .import_local_asset(&doc_path, StorageMode::ExternalRef, Sensitivity::Normal)
        .expect("import doc");
    let doc_local = store.selected_asset_local_path();

    let second_img_path = temp.path().join("snapshot.png");
    std::fs::write(&second_img_path, b"\x89PNG\r\n\x1a\nother").unwrap();

    store.add_composer_asset_chip(&img_rec, img_local.as_deref());
    store.add_composer_asset_chip(&img_rec, img_local.as_deref());
    store.add_composer_asset_chip(&doc_rec, doc_local.as_deref());
    store.add_composer_chip(
        ContextChipKind::Asset,
        "snapshot.png",
        second_img_path.to_str().unwrap(),
    );
    assert_eq!(store.composer_chips.len(), 3);
    assert_eq!(store.composer_chips[0].kind, ContextChipKind::Image);
    assert_eq!(store.composer_chips[1].kind, ContextChipKind::Asset);
    assert_eq!(store.composer_chips[2].kind, ContextChipKind::Asset);

    let (tid, _turn_id, prompt) = store
        .submit_composer_text("Inspect these assets")
        .expect("submit composer");
    assert!(prompt.contains("Image arch.png ("));
    assert!(prompt.contains("@asset:design.md (session | document | "));
    assert!(prompt.contains("Image snapshot.png ("));

    if let Some(t) = store.threads.iter_mut().find(|t| t.id == tid) {
        t.status = crate::domain::SessionStatus::Idle;
    }
    let queued_chips = vec![
        crate::domain::ContextChip {
            id: "c1".to_owned(),
            kind: ContextChipKind::Asset,
            label: "spec.md".to_owned(),
            detail: "global | document | a1 | path: /tmp/spec.md".to_owned(),
        },
        crate::domain::ContextChip {
            id: "c2".to_owned(),
            kind: ContextChipKind::Asset,
            label: "plot.png".to_owned(),
            detail: "/tmp/plot.png".to_owned(),
        },
    ];
    let (_, _, prep_prompt) = store
        .prepare_turn_for_thread_with_chips(&tid, "Follow up", queued_chips)
        .expect("prepare ok")
        .expect("dispatched");
    assert!(prep_prompt.contains("@asset:spec.md (global | document | a1 | path: /tmp/spec.md)"));
    assert!(prep_prompt.contains("Image plot.png (/tmp/plot.png)"));
}

#[test]
fn project_asset_dir_stays_stable_and_env_vars_match_resolved_dirs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);
    let repo = temp.path().join("fresh-repo");
    std::fs::create_dir_all(&repo).unwrap();

    store.assets.global_dir_override = None;
    store.assets.project_dir_override = None;
    store.assets.session_dir_override = None;

    let vars_before = store.collect_asset_space_env_vars(Some(&repo), Some("proj-1"));
    let proj_before = vars_before
        .iter()
        .find(|(k, _)| k == "QIOQIO_ASSETS_PROJECT_DIR")
        .map(|(_, v)| PathBuf::from(v))
        .expect("QIOQIO_ASSETS_PROJECT_DIR present");
    assert_eq!(proj_before, repo.join(".qioqio/assets"));
    assert!(!vars_before.iter().any(|(k, _)| k == "QIOQIO_ASSET_SESSION_DIR"));

    std::fs::create_dir_all(repo.join(".qioqio/sessions/desktop-t1")).unwrap();
    let vars_after = store.collect_asset_space_env_vars(Some(&repo), Some("proj-1"));
    let proj_after = vars_after
        .iter()
        .find(|(k, _)| k == "QIOQIO_ASSETS_PROJECT_DIR")
        .map(|(_, v)| PathBuf::from(v))
        .expect("QIOQIO_ASSETS_PROJECT_DIR present");
    assert_eq!(proj_after, proj_before);

    let custom_global = temp.path().join("custom-global");
    let custom_proj = temp.path().join("custom-proj");
    store.assets.global_dir_override = Some(custom_global.clone());
    store.assets.project_dir_override = Some(custom_proj.clone());
    let vars_override = store.collect_asset_space_env_vars(Some(&repo), Some("proj-1"));
    assert!(vars_override.contains(&(
        "QIOQIO_ASSETS_GLOBAL_DIR".to_owned(),
        custom_global.display().to_string(),
    )));
    assert!(vars_override.contains(&(
        "QIOQIO_ASSETS_PROJECT_DIR".to_owned(),
        custom_proj.display().to_string(),
    )));

    // Active Dev Showcase temp sandbox overrides must NEVER leak into live harness env vars.
    let showcase_root = temp.path().join("qioqio-dev-asset-showcase-9999");
    store.assets.global_dir_override = Some(showcase_root.join("global"));
    store.assets.project_dir_override = Some(showcase_root.join("project"));
    store.assets.session_dir_override = Some(showcase_root.join("session"));
    assert!(store.is_asset_showcase_active());
    let vars_showcase = store.collect_asset_space_env_vars(Some(&repo), Some("proj-1"));
    assert!(
        !vars_showcase
            .iter()
            .any(|(k, _)| k == "QIOQIO_ASSET_SESSION_DIR"),
        "showcase sandbox must not export QIOQIO_ASSET_SESSION_DIR into live turns"
    );
    let proj_live = vars_showcase
        .iter()
        .find(|(k, _)| k == "QIOQIO_ASSETS_PROJECT_DIR")
        .map(|(_, v)| PathBuf::from(v))
        .expect("real project asset dir resolved during showcase");
    assert_eq!(proj_live, repo.join(".qioqio/assets"));
}

#[test]
fn inline_create_link_lifecycle_and_filtered_path_and_fit_zoom() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);
    store.set_assets_scope(AssetScope::Session);

    let a = store
        .create_inline_asset(
            AssetKind::Entity,
            "Gateway".into(),
            "Ingress".into(),
            "10.0.0.1".into(),
            vec!["net".into()],
            Sensitivity::Normal,
        )
        .expect("create a");
    let b = store
        .create_inline_asset(
            AssetKind::Entity,
            "Worker".into(),
            "App tier".into(),
            "10.0.1.2".into(),
            vec!["app".into()],
            Sensitivity::Normal,
        )
        .expect("create b");
    let c = store
        .create_inline_asset(
            AssetKind::Entity,
            "Vault".into(),
            "Secret store".into(),
            "10.0.2.3".into(),
            vec!["db".into()],
            Sensitivity::Secret,
        )
        .expect("create c");

    assert_eq!(store.asset_title_by_id(&a.id).as_deref(), Some("Gateway"));

    let l1 = store
        .upsert_asset_link(&a.id, "routes_to", &b.id, LinkState::Verified, "ok".into())
        .expect("link a->b");
    let l2 = store
        .upsert_asset_link(&b.id, "queries", &c.id, LinkState::Untested, "pending".into())
        .expect("link b->c");
    let l_direct = store
        .upsert_asset_link(&a.id, "direct", &c.id, LinkState::Failed, "blocked".into())
        .expect("link a->c failed");

    // Default shortest path excludes Failed -> uses 2-hop a->b->c
    store.set_assets_path_source(Some(a.id.clone()));
    store.select_asset(Some(c.id.clone()));
    assert_eq!(
        store.assets.path_result.as_ref().map(|p| (p.found, p.hop_count)),
        Some((true, 2))
    );

    // Filtering by Failed allows tracing the failed direct edge (1 hop)
    store.set_assets_graph_state_filter(Some(LinkState::Failed));
    assert_eq!(
        store.assets.path_result.as_ref().map(|p| (p.found, p.hop_count)),
        Some((true, 1))
    );
    store.set_assets_graph_state_filter(None);

    // Update link state & delete link
    let updated = store
        .update_asset_link_state(&l2.id, LinkState::Verified)
        .expect("update l2");
    assert_eq!(updated.state, LinkState::Verified);
    store.delete_asset_link(&l_direct.id).expect("delete failed edge");
    assert_eq!(
        store
            .assets
            .graph_snapshot
            .as_ref()
            .map(|g| g.edges.len()),
        Some(2)
    );
    assert!(store.assets.graph_snapshot.as_ref().unwrap().edges.iter().any(|e| e.id == l1.id));

    // Fit graph layout preserves custom drag offsets while computing valid zoom/pan
    store.assets.graph_node_offsets.insert(b.id.clone(), (24.0, -18.0));
    store.assets.graph_viewport_size = (800.0, 500.0);
    store.assets.fit_graph_layout();
    assert_eq!(store.assets.graph_node_offsets.get(&b.id), Some(&(24.0, -18.0)));
    assert!((0.45..=1.25).contains(&store.assets.graph_zoom));

    // Anchor-preserving zoom keeps anchor world point invariant
    let anchor = (320.0, 210.0);
    let old_z = store.assets.graph_zoom;
    let old_pan = store.assets.graph_pan;
    let wx_before = (anchor.0 - old_pan.0) / old_z;
    let wy_before = (anchor.1 - old_pan.1) / old_z;
    store.assets.zoom_graph_at(1.2, anchor);
    let new_z = store.assets.graph_zoom;
    let new_pan = store.assets.graph_pan;
    let wx_after = (anchor.0 - new_pan.0) / new_z;
    let wy_after = (anchor.1 - new_pan.1) / new_z;
    assert!((wx_before - wx_after).abs() < 0.01);
    assert!((wy_before - wy_after).abs() < 0.01);
}

#[test]
fn assets_ctrl_shift_multi_select_and_batch_operations() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);
    store.set_assets_scope(AssetScope::Session);

    let f1 = temp.path().join("alpha.md");
    let f2 = temp.path().join("beta.md");
    let f3 = temp.path().join("gamma.md");
    let f4 = temp.path().join("secret.txt");
    std::fs::write(&f1, "alpha").unwrap();
    std::fs::write(&f2, "beta").unwrap();
    std::fs::write(&f3, "gamma").unwrap();
    std::fs::write(&f4, "top-secret").unwrap();

    let _a1 = store
        .import_local_asset(&f1, StorageMode::ManagedBlob, Sensitivity::Normal)
        .unwrap();
    let _a2 = store
        .import_local_asset(&f2, StorageMode::ExternalRef, Sensitivity::Normal)
        .unwrap();
    let _a3 = store
        .import_local_asset(&f3, StorageMode::ManagedBlob, Sensitivity::Normal)
        .unwrap();
    let _a4 = store
        .import_local_asset(&f4, StorageMode::ManagedBlob, Sensitivity::Secret)
        .unwrap();

    store.refresh_assets_snapshot();
    assert_eq!(store.assets.items.len(), 4);
    let ids: Vec<String> = store.assets.items.iter().map(|i| i.id.clone()).collect();

    // 1. Plain click selects single item & sets anchor
    store.handle_asset_item_click(&ids[0], false, false);
    assert_eq!(store.assets.selected_asset_id.as_deref(), Some(ids[0].as_str()));
    assert!(!store.is_asset_multi_select_active());

    // 2. Ctrl+Click upgrades single selection -> multi-selection `{ids[0], ids[2]}`
    store.handle_asset_item_click(&ids[2], true, false);
    assert!(store.is_asset_multi_select_active());
    assert_eq!(store.multi_selection_count(), 2);
    assert!(store.is_asset_selected(&ids[0]));
    assert!(!store.is_asset_selected(&ids[1]));
    assert!(store.is_asset_selected(&ids[2]));
    assert!(store.assets.selected_detail.is_none());

    // 3. Ctrl+Click again toggles `ids[2]` back off
    store.handle_asset_item_click(&ids[2], true, false);
    assert_eq!(store.multi_selection_count(), 1);
    assert!(store.is_asset_selected(&ids[0]));
    assert!(!store.is_asset_selected(&ids[2]));

    // 4. Plain click `ids[1]` then Shift+Click `ids[3]` selects contiguous visual range `[1..=3]`
    store.handle_asset_item_click(&ids[1], false, false);
    store.handle_asset_item_click(&ids[3], false, true);
    assert_eq!(store.multi_selection_count(), 3);
    assert!(!store.is_asset_selected(&ids[0]));
    assert!(store.is_asset_selected(&ids[1]));
    assert!(store.is_asset_selected(&ids[2]));
    assert!(store.is_asset_selected(&ids[3]));

    // 5. Shift+Click back to `ids[0]` pivots around the preserved anchor `ids[1]` -> `{ids[0], ids[1]}`
    store.handle_asset_item_click(&ids[0], false, true);
    assert_eq!(store.multi_selection_count(), 2);
    assert!(store.is_asset_selected(&ids[0]));
    assert!(store.is_asset_selected(&ids[1]));
    assert!(!store.is_asset_selected(&ids[2]));

    // 6. Select all + batch promote skips Secret asset while promoting Normal assets
    store.select_all_visible_assets();
    assert_eq!(store.multi_selection_count(), 4);
    let all_ids: Vec<String> = store
        .selected_visible_assets()
        .into_iter()
        .map(|r| r.id)
        .collect();
    let (promoted, skipped_secret) = store
        .promote_assets_batch(AssetScope::Session, &all_ids, AssetScope::Project)
        .expect("batch promote");
    assert_eq!(promoted, 3);
    assert_eq!(skipped_secret, 1);

    // 7. Batch delete removes selected assets and preserves ExternalRef file on disk
    let del_ids = vec![ids[0].clone(), ids[1].clone()];
    let deleted = store
        .delete_assets_batch(AssetScope::Session, &del_ids)
        .expect("batch delete");
    assert_eq!(deleted, 2);
    assert_eq!(store.assets.items.len(), 2);
    assert!(f2.is_file(), "external ref source file must remain on disk");
}

#[test]
fn all_scope_aggregation_facets_write_defaults_and_session_to_global_promotion() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);

    // Default landing is All scope; default write target resolves to Project when available.
    assert_eq!(store.assets.scope_filter, AssetScopeFilter::All);
    assert_eq!(store.default_write_asset_scope(), AssetScope::Project);
    assert_eq!(store.default_chat_capture_asset_scope(), AssetScope::Session);

    let g_dir = store.resolved_asset_dir(AssetScope::Global).unwrap();
    let p_dir = store.resolved_asset_dir(AssetScope::Project).unwrap();
    let s_dir = store.resolved_asset_dir(AssetScope::Session).unwrap();

    let mut g_ent = NewAssetInput::inline(AssetKind::Entity, "Org Alpha", "");
    g_ent.attrs_json.insert("type".to_owned(), serde_json::json!("organization"));
    g_ent.tags = vec!["tier1".to_owned()];
    AssetStore::open(&g_dir, AssetScope::Global).unwrap().put(g_ent).unwrap();

    let mut p_ent = NewAssetInput::inline(AssetKind::Entity, "Node 192.0.2.10", "");
    p_ent.attrs_json.insert("type".to_owned(), serde_json::json!("host"));
    p_ent.attrs_json.insert("region".to_owned(), serde_json::json!("ap-east"));
    p_ent.tags = vec!["tier1".to_owned(), "edge".to_owned()];
    AssetStore::open(&p_dir, AssetScope::Project).unwrap().put(p_ent).unwrap();

    let s_normal = AssetStore::open(&s_dir, AssetScope::Session)
        .unwrap()
        .put(NewAssetInput::inline(AssetKind::Note, "Session Note", "shareable"))
        .unwrap();
    let mut s_sec_in = NewAssetInput::inline(AssetKind::Note, "Session Secret", "redacted");
    s_sec_in.sensitivity = Sensitivity::Secret;
    let s_secret = AssetStore::open(&s_dir, AssetScope::Session)
        .unwrap()
        .put(s_sec_in)
        .unwrap();

    store.refresh_assets_snapshot();
    assert_eq!(store.assets.items.len(), 4);
    assert_eq!(store.assets.scope_counts.global, 1);
    assert_eq!(store.assets.scope_counts.project, 1);
    assert_eq!(store.assets.scope_counts.session, 2);
    assert_eq!(store.assets.scope_counts.all, 4);
    assert_eq!(store.assets.entity_subtype_counts.get("host"), Some(&1));
    assert_eq!(store.assets.entity_subtype_counts.get("organization"), Some(&1));
    assert_eq!(store.assets.tag_counts.get("tier1"), Some(&2));

    // Inline attr:key=value search filters across All scopes cleanly.
    store.set_assets_search_query("attr:region=ap-east");
    assert_eq!(store.assets.items.len(), 1);
    assert_eq!(store.assets.items[0].title, "Node 192.0.2.10");
    store.reset_all_assets_filters();
    assert_eq!(store.assets.items.len(), 4);

    // Direct Session -> Global promotion: Secret blocked, Normal allowed!
    store.select_asset_in_scope(AssetScope::Session, Some(s_secret.id.clone()));
    let err = store
        .promote_selected_asset(AssetScope::Global)
        .expect_err("secret session->global must be forbidden");
    assert!(err.contains("forbidden"));

    store.select_asset_in_scope(AssetScope::Session, Some(s_normal.id.clone()));
    let promoted = store
        .promote_selected_asset(AssetScope::Global)
        .expect("normal session->global promotion succeeds");
    assert_eq!(promoted.scope, AssetScope::Global);
    assert_eq!(promoted.title, "Session Note");
}

#[test]
fn m16_live_status_defaults_off_and_toggles_cleanly() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);

    let initial = store.m16_asset_space_status();
    assert!(!initial.enabled, "M16 must remain OFF by default for KV-cache hygiene");

    store.toggle_m16_asset_space();
    let enabled_st = store.m16_asset_space_status();
    assert!(enabled_st.enabled);
    assert!(enabled_st.allow_agent_writes);

    store.toggle_m16_agent_writes();
    let ro_st = store.m16_asset_space_status();
    assert!(ro_st.enabled);
    assert!(!ro_st.allow_agent_writes);

    store.open_m16_module_settings(0.0);
    assert_eq!(store.primary_mode, PrimaryMode::Settings);
    assert_eq!(store.settings_tab, crate::state::SettingsTab::Modules);
    assert_eq!(store.modules_expanded_id.as_deref(), Some("m16_asset_space"));
}

#[test]
fn structured_import_wizard_subgraph_focus_export_and_chat_capture() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut store = test_store(&temp);
    store.set_assets_scope(AssetScope::Project);

    // 1. Parse synthetic CSV into wizard, configure 2-node + 1-edge graph mapping, execute twice (upsert dedup)
    let csv_path = temp.path().join("inventory.csv");
    std::fs::write(
        &csv_path,
        "org,node,channel,proto\nAcme Corp,node-1,443,https\nAcme Corp,node-2,8443,https\nBeta Ltd,node-3,22,ssh\n",
    )
    .unwrap();
    store.open_structured_import_wizard(Some(csv_path.clone()));
    {
        let wiz = store.assets.import_wizard.as_mut().expect("wizard open");
        wiz.mode = StructuredImportMode::MultiNodeGraph;
        wiz.spec.nodes = vec![
            qioqio_assets::NodeMappingSpec {
                alias: "org".to_owned(),
                kind: AssetKind::Entity,
                subtype: Some("org".to_owned()),
                title_template: "{org}".to_owned(),
                summary_template: String::new(),
                tag_columns: vec![],
                static_tags: vec!["import".to_owned()],
                attr_columns: vec![],
                dedup_policy: qioqio_assets::UpsertMatchPolicy::ByKindAndTitle,
                sensitivity: Sensitivity::Normal,
            },
            qioqio_assets::NodeMappingSpec {
                alias: "node".to_owned(),
                kind: AssetKind::Entity,
                subtype: Some("endpoint".to_owned()),
                title_template: "{node}:{channel}".to_owned(),
                summary_template: String::new(),
                tag_columns: vec![],
                static_tags: vec![],
                attr_columns: vec!["channel".to_owned(), "proto".to_owned()],
                dedup_policy: qioqio_assets::UpsertMatchPolicy::ByKindAndTitle,
                sensitivity: Sensitivity::Normal,
            },
        ];
        wiz.spec.edges = vec![qioqio_assets::EdgeMappingSpec {
            src_alias: "org".to_owned(),
            rel: "owns".to_owned(),
            dst_alias: "node".to_owned(),
            state: LinkState::Discovered,
            note_template: String::new(),
        }];
    }
    let r1 = store.execute_structured_import_wizard().expect("first import");
    assert_eq!(r1.nodes_created, 5); // 2 orgs + 3 endpoints
    assert_eq!(r1.edges_upserted, 3);

    let r2 = store.execute_structured_import_wizard().expect("second idempotent import");
    assert_eq!(r2.nodes_created, 0);
    assert_eq!(r2.nodes_updated, 5);
    store.close_structured_import_wizard();

    // 2. Focus on "Acme Corp" subgraph -> restricts visible items to Acme Corp + its 2 endpoints (3 total)
    let acme_id = store
        .assets
        .items
        .iter()
        .find(|i| i.title == "Acme Corp")
        .map(|i| i.id.clone())
        .expect("Acme Corp present");
    store.set_assets_focus_root(AssetScope::Project, acme_id);
    assert_eq!(store.assets.items.len(), 3);
    assert!(store.assets.items.iter().all(|i| i.title != "Beta Ltd"));

    // 3. Export focused view to CSV & JSONL (skipping secrets by default)
    let mut sec = NewAssetInput::inline(AssetKind::Note, "Secret Note", "top-secret");
    sec.sensitivity = Sensitivity::Secret;
    let p_dir = store.resolved_asset_dir(AssetScope::Project).unwrap();
    AssetStore::open(&p_dir, AssetScope::Project).unwrap().put(sec).unwrap();
    store.clear_assets_focus_root();
    assert_eq!(store.assets.items.len(), 6);

    let out_csv = temp.path().join("export.csv");
    let exported = store
        .export_visible_assets_structured(&out_csv, false, false)
        .expect("export csv");
    assert_eq!(exported, 5);
    let csv_text = std::fs::read_to_string(&out_csv).unwrap();
    assert!(!csv_text.contains("Secret Note"));
    assert!(csv_text.contains("Acme Corp"));

    // 4. Folder recursive import + Chat snippet & image capture
    let batch_dir = temp.path().join("folder-batch");
    std::fs::create_dir_all(batch_dir.join("nested")).unwrap();
    std::fs::write(batch_dir.join("a.txt"), "file a").unwrap();
    std::fs::write(batch_dir.join("nested/b.md"), "# file b").unwrap();
    let ok_count = store.import_local_folder(&batch_dir, StorageMode::ManagedBlob);
    assert_eq!(ok_count, 2);

    let snip = store
        .save_chat_snippet_to_assets("rust", "fn main() { println!(\"hi\"); }")
        .expect("save chat snippet");
    assert_eq!(snip.scope, AssetScope::Session);
    assert_eq!(snip.kind, AssetKind::Snippet);

    let chat_img = temp.path().join("shot.png");
    std::fs::write(&chat_img, b"\x89PNG\r\n\x1a\nfake").unwrap();
    let img_rec = store
        .save_chat_image_to_assets(&chat_img, "Captured View")
        .expect("save chat image");
    assert_eq!(img_rec.scope, AssetScope::Session);
    assert_eq!(img_rec.kind, AssetKind::Image);
}
