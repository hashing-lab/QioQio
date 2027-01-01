//! Headless GPUI UI interaction & layout tests for the pure-Rust native
//! 3-layer Asset Space Explorer (`PrimaryMode::Assets`) and Composer `@asset` mentions.
//!
//! Run with:
//! ```bash
//! cargo test --locked -p qioqio-desktop --test ui_assets
//! ```

mod ui_harness;

use std::collections::BTreeMap;
use std::path::Path;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, ElementId, TestAppContext};
use qioqio_assets::{
    AssetKind, AssetScope, AssetSpacePaths, AssetStore, LinkAssetInput, LinkState, NewAssetInput,
    Sensitivity, StorageMode,
};
use serde_json::json;

use qioqio_desktop::domain::{ContextChipKind, ThemePreference};
use qioqio_desktop::state::{AssetGraphSubView, AssetViewMode, PrimaryMode};

use ui_harness::UiDriver;

/// Generates a valid uncompressed RGBA PNG of `(width, height)` for GPUI image decode & sniff tests.
fn make_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }
    fn push_chunk(out: &mut Vec<u8>, kind: [u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(payload);
        let mut crc_in = Vec::with_capacity(4 + payload.len());
        crc_in.extend_from_slice(&kind);
        crc_in.extend_from_slice(payload);
        out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
    }

    let mut row = Vec::with_capacity(1 + (width as usize) * 4);
    row.push(0);
    for _ in 0..width {
        row.extend_from_slice(&rgba);
    }
    let mut raw = Vec::with_capacity(row.len() * (height as usize));
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }

    let mut zlib = vec![0x78, 0x01];
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let is_final = offset + chunk_len == raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len16 = chunk_len as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in &raw {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

    let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_chunk(&mut png, *b"IHDR", &ihdr);
    push_chunk(&mut png, *b"IDAT", &zlib);
    push_chunk(&mut png, *b"IEND", &[]);
    png
}

struct SeededScopeDirs {
    global_dir: std::path::PathBuf,
    project_dir: std::path::PathBuf,
    session_dir: std::path::PathBuf,
}

fn configure_isolated_asset_scopes(ui: &UiDriver, cx: &mut TestAppContext, root: &Path) -> SeededScopeDirs {
    let dirs = SeededScopeDirs {
        global_dir: root.join("assets-global"),
        project_dir: root.join("assets-project"),
        session_dir: root.join("assets-session"),
    };
    ui.store_update(cx, |s| {
        s.assets.global_dir_override = Some(dirs.global_dir.clone());
        s.assets.project_dir_override = Some(dirs.project_dir.clone());
        s.assets.session_dir_override = Some(dirs.session_dir.clone());
    });
    dirs
}

#[gpui_kit::test]
fn ui_assets_filter_column_and_gallery_fit_narrow_and_wide_windows(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};
    for (width, font) in [(920.0, 20.0), (1392.0, 16.0)] {
        let tmp = tempfile::tempdir().unwrap();
        let ui = UiDriver::launch_with_size(cx, size(px(width), px(820.0)));
        let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());
        let store = AssetStore::open(&dirs.global_dir, AssetScope::Global).unwrap();
        let mut image = NewAssetInput::managed_blob_bytes(
            AssetKind::Image,
            "Workspace overview.png",
            make_solid_png(96, 54, [12, 92, 156, 255]),
        );
        image.mime_type = Some("image/png".into());
        let rec = store.put(image).unwrap();
        ui.store_update(cx, |s| s.set_ui_font_size(font));
        ui.click(cx, "sb-assets");
        ui.click(cx, "assets-scope-global");
        let rail = ui.bounds(cx, "assets-left-rail");
        let title = ui.bounds(cx, "assets-collection-title");
        let tools = ui.bounds(cx, "assets-collection-tools");
        let search = ui.bounds(cx, "assets-search-input");
        let views = ui.bounds(cx, "assets-view-toggle");
        let card_id = ElementId::Name(format!("asset-card-{}", rec.id).into());
        let preview_id = ElementId::Name(format!("asset-preview-{}", rec.id).into());
        let card = ui.bounds(cx, card_id.clone());
        let preview = ui.bounds(cx, preview_id);
        assert!(rail.top() <= title.top() && rail.right() <= title.left());
        assert!(title.bottom() <= tools.top() && tools.bottom() <= card.top());
        assert!((card.left() - title.left()).abs() <= px(1.0));
        assert!(search.size.width >= px(150.0) && search.right() <= views.left());
        assert!(views.right() <= px(width) && views.right() <= tools.right() + px(1.0));
        assert!(preview.size.height >= px(128.0) && preview.bottom() < card.bottom());
        ui.click(cx, card_id);
        ui.assert_visible(cx, "assets-detail-drawer");
        assert_eq!(ui.bounds(cx, "assets-collection-tools"), tools);
        ui.click(cx, "assets-rail-toggle");
        ui.assert_absent(cx, "assets-left-rail");
        assert!(ui.bounds(cx, "assets-collection-title").left() < title.left());
    }
}

#[gpui_kit::test]
fn ui_assets_navigation_themes_scopes_filters_fts5_search_and_view_toggle(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let global_store = AssetStore::open(&dirs.global_dir, AssetScope::Global).unwrap();
    let project_store = AssetStore::open(&dirs.project_dir, AssetScope::Project).unwrap();
    let session_store = AssetStore::open(&dirs.session_dir, AssetScope::Session).unwrap();

    let mut g_doc = NewAssetInput::inline(
        AssetKind::Document,
        "Global Architecture Guide",
        "Layered workspace architecture specification",
    );
    g_doc.summary = "Canonical workspace architecture guide.".to_owned();
    g_doc.tags = vec!["arch".to_owned(), "global".to_owned()];
    let g_doc_rec = global_store.put(g_doc).unwrap();

    let mut g_ent = NewAssetInput::inline(
        AssetKind::Entity,
        "Payment Gateway Service",
        "entity: payments-v2",
    );
    g_ent.tags = vec!["service".to_owned()];
    let g_ent_rec = global_store.put(g_ent).unwrap();

    let mut g_snip = NewAssetInput::inline(
        AssetKind::Snippet,
        "WAL Pragma Snippet",
        "PRAGMA journal_mode = WAL;",
    );
    g_snip.tags = vec!["sqlite".to_owned()];
    let g_snip_rec = global_store.put(g_snip).unwrap();

    let mut g_img = NewAssetInput::managed_blob_bytes(
        AssetKind::Image,
        "Topology Diagram",
        make_solid_png(64, 48, [0x32, 0x6D, 0xA0, 0xFF]),
    );
    g_img.mime_type = Some("image/png".to_owned());
    let g_img_rec = global_store.put(g_img).unwrap();

    let p_rec = project_store
        .put(NewAssetInput::inline(
            AssetKind::Document,
            "Project API Schema",
            "openapi: 3.1.0",
        ))
        .unwrap();

    let s_rec = session_store
        .put(NewAssetInput::inline(
            AssetKind::Note,
            "Session Debug Scratchpad",
            "ephemeral findings",
        ))
        .unwrap();

    // 1. Click sidebar "sb-assets" -> enters PrimaryMode::Assets
    ui.assert_visible(cx, "sb-assets");
    ui.click(cx, "sb-assets");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Assets);
    ui.assert_visible(cx, "assets-explorer-root");
    ui.assert_visible(cx, "assets-card-grid");

    // 2. Render cleanly across all 3 brand theme families (Cream, Midnight, Light, Night/Dark)
    for theme in [
        ThemePreference::QioQioCream,
        ThemePreference::QioQioMidnight,
        ThemePreference::Light,
        ThemePreference::Dark,
    ] {
        ui.store_update(cx, |s| {
            s.set_theme_mode(theme);
        });
        ui.assert_visible(cx, "assets-explorer-root");
        ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", g_doc_rec.id).into()));
    }

    // 3. Switch scopes: Global -> Project -> Session -> Global
    ui.click(cx, "assets-scope-project");
    assert_eq!(ui.store_read(cx, |s| s.assets.scope), AssetScope::Project);
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", p_rec.id).into()));
    ui.assert_absent(cx, ElementId::Name(format!("asset-card-{}", g_doc_rec.id).into()));

    ui.click(cx, "assets-scope-session");
    assert_eq!(ui.store_read(cx, |s| s.assets.scope), AssetScope::Session);
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", s_rec.id).into()));
    ui.assert_absent(cx, ElementId::Name(format!("asset-card-{}", p_rec.id).into()));

    ui.click(cx, "assets-scope-global");
    assert_eq!(ui.store_read(cx, |s| s.assets.scope), AssetScope::Global);
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 4);

    // 4. Kind filter pills (Image, Document, Entity, Snippet, All)
    ui.click(cx, "assets-kind-image");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", g_img_rec.id).into()));

    ui.click(cx, "assets-kind-document");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", g_doc_rec.id).into()));

    ui.click(cx, "assets-kind-entity");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", g_ent_rec.id).into()));

    ui.click(cx, "assets-kind-snippet");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", g_snip_rec.id).into()));

    ui.click(cx, "assets-kind-all");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 4);

    // 5. FTS5 search via assets_search_input (focus + keyboard input fires InputEvent::Change)
    let shell = ui.shell.clone();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let inp = shell.read(cx).assets_search_input();
        inp.update(cx, |i, cx| {
            i.focus(window, cx);
        });
        window.render_frame(cx);
    })
    .expect("focus assets search input");
    ui.input(cx, "journal_mode");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    assert_eq!(ui.store_read(cx, |s| s.assets.items[0].id.clone()), g_snip_rec.id);

    // Reset filters clears both search and kind
    ui.click(cx, "assets-reset-filters");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 4);

    // 6. Toggle Card / List dual view
    ui.click(cx, "assets-view-list");
    assert_eq!(ui.store_read(cx, |s| s.assets.view_mode), AssetViewMode::List);
    ui.assert_visible(cx, "assets-list-view");
    ui.assert_visible(cx, ElementId::Name(format!("asset-row-{}", g_doc_rec.id).into()));

    ui.click(cx, "assets-view-card");
    assert_eq!(ui.store_read(cx, |s| s.assets.view_mode), AssetViewMode::Card);
    ui.assert_visible(cx, "assets-card-grid");

    // 7. Back button returns to Workspace
    ui.assert_visible(cx, "hdr-assets-title");
    ui.assert_absent(cx, "assets-nav-back");
    ui.click(cx, "hdr-page-back");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
}

#[gpui_kit::test]
fn ui_assets_detail_drawer_renders_image_markdown_attrs_and_clickable_links(
    cx: &mut TestAppContext,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let store = AssetStore::open(&dirs.global_dir, AssetScope::Global).unwrap();
    let mut attrs = BTreeMap::new();
    attrs.insert("resolution".to_owned(), json!("120x80"));
    attrs.insert("owner".to_owned(), json!("platform-team"));

    let mut img_in = NewAssetInput::managed_blob_bytes(
        AssetKind::Image,
        "System Architecture PNG",
        make_solid_png(120, 80, [0x24, 0x68, 0xA8, 0xFF]),
    );
    img_in.mime_type = Some("image/png".to_owned());
    img_in.summary = "## Overview\n\nRendered **architecture** diagram with `QioQio` storage layers.".to_owned();
    img_in.attrs_json = attrs;
    img_in.tags = vec!["diagram".to_owned(), "png".to_owned()];
    let img_rec = store.put(img_in).unwrap();

    let mut doc_in = NewAssetInput::inline(
        AssetKind::Document,
        "Design Spec Markdown",
        "Line 1: Asset Space specification\nLine 2: WAL + FTS5",
    );
    doc_in.summary = "Detailed specification referenced by the architecture diagram.".to_owned();
    let doc_rec = store.put(doc_in).unwrap();

    let link = store
        .link(LinkAssetInput {
            src_id: img_rec.id.clone(),
            rel: "documents".to_owned(),
            dst_id: doc_rec.id.clone(),
            state: LinkState::Verified,
            evidence_asset_id: None,
            note: "Verified design diagram link".to_owned(),
        })
        .unwrap();

    ui.click(cx, "sb-assets");
    ui.click(cx, ElementId::Name(format!("asset-card-{}", img_rec.id).into()));

    // Image preview, Markdown summary, and (after scrolling drawer) attrs table & outbound link visible
    ui.assert_visible(cx, "assets-detail-drawer");
    ui.assert_visible(cx, "assets-drawer-image-preview");
    ui.assert_visible(cx, "assets-drawer-summary-md");
    ui.scroll(cx, "assets-detail-drawer", -360.0);
    ui.assert_visible(cx, "assets-drawer-attrs-table");
    ui.assert_visible(cx, "assets-drawer-links");
    let out_link_id = ElementId::Name(format!("assets-link-out-{}", link.id).into());
    ui.assert_visible(cx, out_link_id.clone());

    // Clicking the linked asset switches selected_asset_id directly to the linked document
    ui.click(cx, out_link_id);
    assert_eq!(
        ui.store_read(cx, |s| s.assets.selected_asset_id.clone()).as_deref(),
        Some(doc_rec.id.as_str())
    );
    ui.scroll(cx, "assets-detail-drawer", 360.0);
    ui.assert_visible(cx, "assets-drawer-excerpt");
    ui.assert_visible(cx, ElementId::Name(format!("assets-link-in-{}", link.id).into()));

    // Closing drawer clears detail panel
    ui.click(cx, "assets-drawer-close");
    ui.assert_absent(cx, "assets-detail-drawer");
}

#[gpui_kit::test]
fn ui_assets_import_modes_and_secret_promotion_gate(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    // Prepare local files on disk
    let png_path = tmp.path().join("snapshot.png");
    std::fs::write(&png_path, make_solid_png(48, 32, [0x44, 0x99, 0x77, 0xFF])).unwrap();
    let ext_doc_path = tmp.path().join("external-notes.md");
    std::fs::write(&ext_doc_path, "# External Reference\nTracked on disk.\n").unwrap();
    let secret_path = tmp.path().join("ephemeral-creds.txt");
    std::fs::write(&secret_path, "API_SECRET=do-not-promote\n").unwrap();

    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-session");
    assert_eq!(ui.store_read(cx, |s| s.assets.scope), AssetScope::Session);

    // Default import mode is Copy (`ManagedBlob`) without a redundant toolbar toggle.
    ui.assert_absent(cx, "assets-import-mode-toggle");

    // 1. Import ManagedBlob image + ExternalRef document
    let blob_rec = ui.store_update(cx, |s| {
        s.import_local_asset(&png_path, StorageMode::ManagedBlob, Sensitivity::Normal)
            .expect("import managed blob")
    });
    assert_eq!(blob_rec.storage_mode, StorageMode::ManagedBlob);
    assert_eq!(blob_rec.kind, AssetKind::Image);
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", blob_rec.id).into()));
    ui.assert_visible(cx, "assets-drawer-image-preview");

    let ext_rec = ui.store_update(cx, |s| {
        s.import_local_asset(&ext_doc_path, StorageMode::ExternalRef, Sensitivity::Normal)
            .expect("import external ref")
    });
    assert_eq!(ext_rec.storage_mode, StorageMode::ExternalRef);
    assert_eq!(ext_rec.kind, AssetKind::Document);
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", ext_rec.id).into()));

    // 2. Import Sensitivity::Secret asset into Session -> Promote is disabled & blocked
    let secret_rec = ui.store_update(cx, |s| {
        s.import_local_asset(&secret_path, StorageMode::ManagedBlob, Sensitivity::Secret)
            .expect("import secret")
    });
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", secret_rec.id).into()));
    ui.assert_visible(cx, "assets-drawer-promote");

    // Attempting to click disabled Promote button must NOT create project DB or promote secret
    ui.click(cx, "assets-drawer-promote");
    assert!(
        !AssetSpacePaths::db_path(&dirs.project_dir).exists(),
        "clicking disabled Promote on a secret asset must never touch project store"
    );
    // Direct store call is also blocked at Rust layer
    let err = ui
        .store_update(cx, |s| s.promote_selected_asset(AssetScope::Project))
        .expect_err("secret promotion must fail in DesktopStore");
    assert!(err.contains("forbidden"));
    assert!(!AssetSpacePaths::db_path(&dirs.project_dir).exists());

    // 3. Select Normal asset in Session -> click Promote -> promotes to Project -> then Global
    ui.click(cx, ElementId::Name(format!("asset-card-{}", blob_rec.id).into()));
    ui.click(cx, "assets-drawer-promote");

    let project_store = AssetStore::open(&dirs.project_dir, AssetScope::Project).unwrap();
    let proj_items = project_store.list(None, None, 20).unwrap();
    assert_eq!(proj_items.len(), 1);
    assert_eq!(proj_items[0].title, "snapshot.png");
    assert!(project_store.get(&secret_rec.id).is_err());

    // Switch to Project scope, select promoted item, click Promote -> promotes to Global
    ui.click(cx, "assets-scope-project");
    ui.click(cx, ElementId::Name(format!("asset-card-{}", proj_items[0].id).into()));
    ui.click(cx, "assets-drawer-promote");

    let global_store = AssetStore::open(&dirs.global_dir, AssetScope::Global).unwrap();
    let global_items = global_store.list(None, None, 20).unwrap();
    assert_eq!(global_items.len(), 1);
    assert_eq!(global_items[0].title, "snapshot.png");
    assert!(global_store.get(&secret_rec.id).is_err());
}

#[gpui_kit::test]
fn ui_assets_insert_into_chat_and_composer_asset_mention(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let session_store = AssetStore::open(&dirs.session_dir, AssetScope::Session).unwrap();
    let mut doc_in = NewAssetInput::inline(
        AssetKind::Document,
        "Runbook Spec",
        "Step 1: Verify health endpoint",
    );
    doc_in.summary = "Service runbook document".to_owned();
    doc_in.tags = vec!["runbook".to_owned()];
    let doc_rec = session_store.put(doc_in).unwrap();

    let mut img_in = NewAssetInput::managed_blob_bytes(
        AssetKind::Image,
        "Flamegraph Capture",
        make_solid_png(32, 32, [0xCC, 0x55, 0x22, 0xFF]),
    );
    img_in.mime_type = Some("image/png".to_owned());
    img_in.summary = "CPU flamegraph".to_owned();
    let img_rec = session_store.put(img_in).unwrap();

    // 1. Insert Reference into Chat from Detail Drawer
    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-session");
    ui.click(cx, ElementId::Name(format!("asset-card-{}", doc_rec.id).into()));
    ui.assert_visible(cx, "assets-drawer-insert-chat");
    ui.click(cx, "assets-drawer-insert-chat");

    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Workspace);
    let chips_after_insert = ui.store_read(cx, |s| s.composer_chips.clone());
    assert_eq!(chips_after_insert.len(), 1);
    assert_eq!(chips_after_insert[0].kind, ContextChipKind::Asset);
    assert_eq!(chips_after_insert[0].label, "Runbook Spec");
    ui.assert_visible(
        cx,
        ElementId::Name(format!("cmp-att-{}", chips_after_insert[0].id).into()),
    );

    // Clear chips and test Composer `@asset` mention popup + click attachment
    ui.store_update(cx, |s| {
        s.composer_chips.clear();
    });

    ui.focus_composer(cx);
    ui.input(cx, "Inspect @asset");
    ui.assert_visible(cx, "composer-autocomplete-popup");
    let doc_popup_id = ElementId::Name(format!("ma-{}", doc_rec.id).into());
    let img_popup_id = ElementId::Name(format!("ma-{}", img_rec.id).into());
    ui.assert_visible(cx, doc_popup_id.clone());
    ui.assert_visible(cx, img_popup_id.clone());

    // Click document asset mention -> attaches structured ContextChipKind::Asset handle
    ui.click(cx, doc_popup_id);
    ui.assert_absent(cx, "composer-autocomplete-popup");

    // Mention image asset via `@asset flame` -> click -> attaches ContextChipKind::Image
    ui.focus_composer(cx);
    ui.input(cx, " and @asset:Flame");
    ui.assert_visible(cx, "composer-autocomplete-popup");
    ui.assert_visible(cx, img_popup_id.clone());
    ui.click(cx, img_popup_id);
    ui.assert_absent(cx, "composer-autocomplete-popup");

    let chips = ui.store_read(cx, |s| s.composer_chips.clone());
    assert_eq!(chips.len(), 2);
    assert_eq!(chips[0].kind, ContextChipKind::Asset);
    assert_eq!(chips[0].label, "Runbook Spec");
    assert!(chips[0].detail.contains(&doc_rec.id));
    assert_eq!(chips[1].kind, ContextChipKind::Image);
    assert_eq!(chips[1].label, "Flamegraph Capture");

    let (_, _, prompt) = ui.store_update(cx, |s| {
        s.submit_composer_text("Compare these")
            .expect("submit composer with asset chips")
    });
    assert!(prompt.contains("@asset:Runbook Spec (session | document | "));
    assert!(prompt.contains("Image Flamegraph Capture ("));
}

#[gpui_kit::test]
fn ui_assets_delete_edit_and_copy_operations(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let ext_file = tmp.path().join("keep-on-disk.md");
    std::fs::write(&ext_file, "# External Reference\nDo not unlink.\n").unwrap();
    let managed_img = tmp.path().join("diagram.png");
    std::fs::write(&managed_img, make_solid_png(32, 32, [0x22, 0x66, 0xAA, 0xFF])).unwrap();

    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-session");

    let ext_rec = ui.store_update(cx, |s| {
        s.import_local_asset(&ext_file, StorageMode::ExternalRef, Sensitivity::Normal)
            .expect("import external ref")
    });
    let blob_rec = ui.store_update(cx, |s| {
        s.import_local_asset(&managed_img, StorageMode::ManagedBlob, Sensitivity::Normal)
            .expect("import managed blob")
    });
    let blob_local_path = ui
        .store_read(cx, qioqio_desktop::state::DesktopStore::selected_asset_local_path)
        .expect("managed blob path");
    assert!(blob_local_path.is_file());

    // 1. Edit button on card opens centered Asset Editor Modal; Cancel closes cleanly.
    ui.click(cx, ElementId::Name(format!("asset-edit-{}", ext_rec.id).into()));
    ui.assert_visible(cx, "assets-editor-modal");
    ui.click(cx, "assets-editor-cancel");
    ui.assert_absent(cx, "assets-editor-modal");
    ui.click(cx, ElementId::Name(format!("asset-card-{}", ext_rec.id).into()));
    ui.assert_visible(cx, "assets-detail-drawer");

    let updated = ui
        .store_update(cx, |s| {
            s.update_asset_metadata(
                AssetScope::Session,
                &ext_rec.id,
                "Renamed Spec".to_owned(),
                "Updated summary".to_owned(),
                vec!["docs".to_owned(), "v2".to_owned()],
                None,
                false,
            )
        })
        .expect("update asset metadata");
    assert_eq!(updated.title, "Renamed Spec");
    assert_eq!(updated.tags, vec!["docs".to_owned(), "v2".to_owned()]);

    // 2. Copy path button in detail drawer copies cleanly and pushes info toast.
    ui.assert_visible(cx, "assets-drawer-copy-btn");
    ui.click(cx, "assets-drawer-copy-btn");

    // 3. Delete button on card opens DeleteConfirmModal; Cancel preserves asset, OK deletes index
    //    only and keeps the original ExternalRef file intact on disk.
    let ext_card_del = ElementId::Name(format!("asset-delete-{}", ext_rec.id).into());
    ui.click(cx, ext_card_del.clone());
    ui.assert_visible(cx, "delete-confirm-modal");
    ui.click(cx, "delete-confirm-cancel");
    ui.assert_absent(cx, "delete-confirm-modal");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 2);

    ui.click(cx, ext_card_del);
    ui.assert_visible(cx, "delete-confirm-modal");
    ui.click(cx, "delete-confirm-ok");
    ui.assert_absent(cx, "delete-confirm-modal");
    ui.assert_absent(cx, ElementId::Name(format!("asset-card-{}", ext_rec.id).into()));
    assert!(ext_file.is_file(), "external ref source file must remain on disk after asset removal");

    // 4. Delete from Detail Drawer removes ManagedBlob asset, closes drawer, and GCs blob on disk.
    ui.click(cx, ElementId::Name(format!("asset-card-{}", blob_rec.id).into()));
    ui.assert_visible(cx, "assets-drawer-delete");
    ui.click(cx, "assets-drawer-delete");
    ui.assert_visible(cx, "delete-confirm-modal");
    ui.click(cx, "delete-confirm-ok");
    ui.assert_absent(cx, "assets-detail-drawer");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 0);
    assert!(
        !blob_local_path.exists(),
        "unreferenced managed blob must be garbage-collected on delete"
    );

    let session_store = AssetStore::open(&dirs.session_dir, AssetScope::Session).unwrap();
    assert!(session_store.list(None, None, 20).unwrap().is_empty());
}

#[gpui_kit::test]
fn ui_assets_graph_topology_matrix_and_shortest_path(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    // Seed a 3-node multi-hop directed topology in Session scope.
    let store = AssetStore::open(&dirs.session_dir, AssetScope::Session).unwrap();
    let n1 = store
        .put(NewAssetInput::inline(AssetKind::Entity, "Edge Proxy", "L0 entry"))
        .unwrap();
    let n2 = store
        .put(NewAssetInput::inline(AssetKind::Entity, "App Worker", "L1 tier"))
        .unwrap();
    let n3 = store
        .put(NewAssetInput::inline(AssetKind::Entity, "Primary DB", "L2 store"))
        .unwrap();
    store
        .link(LinkAssetInput {
            src_id: n1.id.clone(),
            rel: "routes_to".to_owned(),
            dst_id: n2.id.clone(),
            state: LinkState::Verified,
            evidence_asset_id: None,
            note: "verified hop".to_owned(),
        })
        .unwrap();
    store
        .link(LinkAssetInput {
            src_id: n2.id.clone(),
            rel: "queries".to_owned(),
            dst_id: n3.id.clone(),
            state: LinkState::Discovered,
            evidence_asset_id: None,
            note: "second hop".to_owned(),
        })
        .unwrap();

    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-session");
    ui.click(cx, "assets-view-graph");
    assert_eq!(ui.store_read(cx, |s| s.assets.view_mode), AssetViewMode::Graph);
    ui.assert_visible(cx, "assets-graph-root");
    ui.assert_visible(cx, "assets-graph-topology");

    // Pin n1 as path source and select n3 -> shortest path banner computes 2-hop chain.
    ui.click(cx, ElementId::Name(format!("asset-graph-node-{}", n1.id).into()));
    ui.click(cx, "assets-graph-pin-source");
    ui.click(cx, ElementId::Name(format!("asset-graph-node-{}", n3.id).into()));
    ui.assert_visible(cx, "assets-graph-path-banner");
    let path_hops = ui.store_read(cx, |s| {
        s.assets
            .path_result
            .as_ref()
            .filter(|p| p.found)
            .map(|p| p.hop_count)
    });
    assert_eq!(path_hops, Some(2));

    // Switch to Matrix subview and verify matrix rows + uncovered pairs render cleanly.
    ui.click(cx, "assets-graph-subview-matrix");
    assert_eq!(
        ui.store_read(cx, |s| s.assets.graph_subview),
        AssetGraphSubView::Matrix
    );
    ui.assert_visible(cx, "assets-graph-matrix");
}

#[gpui_kit::test]
fn ui_dev_panel_asset_graph_matrix_and_cards_showcase(cx: &mut TestAppContext) {
    let ui = UiDriver::launch_empty_thread(cx);

    // Enable Developer Panel and open it on the Presets tab.
    ui.store_update(cx, |s| {
        s.dev_mock_mode = true;
        s.right_dock_open = true;
        s.right_dock_tab = qioqio_desktop::domain::RightDockTab::DevPanel;
        s.dev_panel_tab = qioqio_desktop::domain::DevPanelTab::Presets;
    });

    // 1. Click "Asset Topology & Path" in Developer Panel -> enters Assets Graph Topology with 3-hop path.
    ui.assert_visible(cx, "dev-asset-showcase-topology");
    ui.click(cx, "dev-asset-showcase-topology");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Assets);
    assert_eq!(ui.store_read(cx, |s| s.assets.scope), AssetScope::Session);
    assert_eq!(ui.store_read(cx, |s| s.assets.view_mode), AssetViewMode::Graph);
    assert_eq!(
        ui.store_read(cx, |s| s.assets.graph_subview),
        AssetGraphSubView::Topology
    );
    ui.assert_visible(cx, "assets-dev-showcase-banner");
    ui.assert_visible(cx, "assets-graph-topology");
    ui.assert_visible(cx, "assets-graph-canvas-viewport");
    ui.assert_visible(cx, "assets-graph-path-banner");

    // Interactive zoom in / zoom out / reset layout + link state filter on the 2D vector canvas.
    let zoom_initial = ui.store_read(cx, |s| s.assets.graph_zoom);
    ui.click(cx, "assets-graph-zoom-in");
    assert!(ui.store_read(cx, |s| s.assets.graph_zoom) > zoom_initial);
    ui.click(cx, "assets-graph-zoom-out");
    ui.click(cx, "assets-graph-state-verified");
    assert_eq!(
        ui.store_read(cx, |s| s.assets.graph_state_filter),
        Some(LinkState::Verified)
    );
    ui.click(cx, "assets-graph-state-all");
    assert_eq!(ui.store_read(cx, |s| s.assets.graph_state_filter), None);
    ui.click(cx, "assets-graph-reset-layout");
    assert!((ui.store_read(cx, |s| s.assets.graph_zoom) - 1.0).abs() < 0.01);

    let hops = ui.store_read(cx, |s| {
        s.assets
            .path_result
            .as_ref()
            .filter(|p| p.found)
            .map(|p| p.hop_count)
    });
    assert_eq!(
        hops,
        Some(3),
        "failed direct shortcut must be skipped in favor of 3-hop verified path"
    );

    // 2. Navigate back to Workspace (Dev Panel stays open) -> click "Coverage Matrix".
    ui.click(cx, "hdr-page-back");
    ui.assert_visible(cx, "dev-asset-showcase-matrix");
    ui.click(cx, "dev-asset-showcase-matrix");
    assert_eq!(
        ui.store_read(cx, |s| s.assets.graph_subview),
        AssetGraphSubView::Matrix
    );
    ui.assert_visible(cx, "assets-graph-matrix");

    // 3. Navigate back -> click "Cards & Image Preview" -> opens Project scope Card view with PNG preview.
    ui.click(cx, "hdr-page-back");
    ui.assert_visible(cx, "dev-asset-showcase-cards");
    ui.click(cx, "dev-asset-showcase-cards");
    assert_eq!(ui.store_read(cx, |s| s.assets.scope), AssetScope::Project);
    assert_eq!(ui.store_read(cx, |s| s.assets.view_mode), AssetViewMode::Card);
    ui.assert_visible(cx, "assets-card-grid");
    ui.assert_visible(cx, "assets-detail-drawer");
    ui.assert_visible(cx, "assets-drawer-image-preview");

    // 4. Inline "Restore Live Assets" button exits showcase sandbox cleanly.
    ui.click(cx, "assets-exit-demo-banner-btn");
    assert!(ui.store_read(cx, |s| !s.is_asset_showcase_active()));
    assert!(ui.store_read(cx, |s| s.assets.session_dir_override.is_none()));
    assert!(ui.store_read(cx, |s| s.assets.project_dir_override.is_none()));
    assert!(ui.store_read(cx, |s| s.assets.global_dir_override.is_none()));
}

#[gpui_kit::test]
fn ui_assets_inline_creator_link_editor_edge_inspector_and_m16_settings(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let _dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    // 1. Open Asset Explorer -> click "+ New" -> opens centered Asset Editor Modal
    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-session");
    ui.assert_visible(cx, "assets-new-btn");
    ui.click(cx, "assets-new-btn");
    ui.assert_visible(cx, "assets-editor-modal");
    ui.click(cx, "assets-editor-cancel");
    ui.assert_absent(cx, "assets-editor-modal");

    let n1 = ui
        .store_update(cx, |s| {
            s.create_inline_asset(
                AssetKind::Entity,
                "Ingress Proxy".into(),
                "Public entry".into(),
                "10.0.0.10".into(),
                vec!["edge".into()],
                Sensitivity::Normal,
            )
        })
        .expect("create n1");
    let n2 = ui
        .store_update(cx, |s| {
            s.create_inline_asset(
                AssetKind::Entity,
                "Internal Admin".into(),
                "Admin panel".into(),
                "10.0.1.20".into(),
                vec!["admin".into()],
                Sensitivity::Normal,
            )
        })
        .expect("create n2");

    // 2. Open "+ Add Link" inside detail drawer and create link n2 -> n1
    ui.assert_visible(cx, "assets-detail-drawer");
    ui.scroll(cx, "assets-detail-drawer", -400.0);
    ui.assert_visible(cx, "assets-drawer-add-link-btn");
    ui.click(cx, "assets-drawer-add-link-btn");
    ui.scroll(cx, "assets-detail-drawer", -500.0);
    ui.assert_visible(cx, "assets-link-create-form");
    ui.click(cx, "assets-link-create-submit");
    ui.assert_absent(cx, "assets-link-create-form");
    assert_eq!(
        ui.store_read(cx, |s| s.assets.graph_snapshot.as_ref().map(|g| g.edges.len())),
        Some(1)
    );
    let edge_id = ui
        .store_read(cx, |s| {
            s.assets
                .graph_snapshot
                .as_ref()
                .and_then(|g| g.edges.first())
                .map(|e| e.id.clone())
        })
        .expect("edge created");

    // 3. Switch to Graph Topology -> click edge pill -> Edge Inspector flips state & deletes link
    ui.click(cx, "assets-view-graph");
    ui.assert_visible(cx, "assets-graph-topology");
    // Preserve drag offsets across Fit View
    ui.store_update(cx, |s| {
        s.assets.graph_node_offsets.insert(n1.id.clone(), (22.0, -14.0));
    });
    ui.click(cx, "assets-graph-fit-view");
    assert_eq!(
        ui.store_read(cx, |s| s.assets.graph_node_offsets.get(&n1.id).copied()),
        Some((22.0, -14.0))
    );

    ui.click(cx, ElementId::Name(format!("asset-canvas-edge-{edge_id}").into()));
    ui.assert_visible(cx, "assets-graph-edge-inspector");
    ui.click(cx, "assets-edge-state-verified");
    assert_eq!(
        ui.store_read(cx, |s| {
            s.assets
                .graph_snapshot
                .as_ref()
                .and_then(|g| g.edges.first())
                .map(|e| e.state)
        }),
        Some(LinkState::Verified)
    );
    ui.click(cx, "assets-edge-insp-delete");
    ui.assert_absent(cx, "assets-graph-edge-inspector");
    assert_eq!(
        ui.store_read(cx, |s| s.assets.graph_snapshot.as_ref().map(|g| g.edges.len())),
        Some(0)
    );

    // 4. Switch to Matrix -> click "+ Link" on uncovered candidate pair to recreate link
    ui.click(cx, "assets-graph-subview-matrix");
    ui.assert_visible(cx, "assets-matrix-link-0");
    ui.click(cx, "assets-matrix-link-0");
    assert_eq!(
        ui.store_read(cx, |s| s.assets.graph_snapshot.as_ref().map(|g| g.edges.len())),
        Some(1)
    );

    // 5. Open Settings -> Modules -> select m16_asset_space -> verify live inspector & "Open Assets"
    ui.store_update(cx, |s| {
        s.navigate_to_mode(PrimaryMode::Settings, 0.0, false);
        s.settings_tab = qioqio_desktop::state::SettingsTab::Modules;
        s.modules_expanded_id = Some("m16_asset_space".to_owned());
    });
    ui.assert_visible(cx, "set-mod-m16-asset-space-live");
    ui.assert_visible(cx, "m16-open-asset-explorer");
    ui.click(cx, "m16-open-asset-explorer");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Assets);
    assert!(!n2.id.is_empty());
}

#[gpui_kit::test]
fn ui_assets_link_form_exposes_all_candidates_past_twelve_and_clears_draft_on_reselect(
    cx: &mut TestAppContext,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let store = AssetStore::open(&dirs.session_dir, AssetScope::Session).unwrap();
    let mut ids = Vec::new();
    for i in 0..15 {
        let rec = store
            .put(NewAssetInput::inline(
                AssetKind::Entity,
                format!("Node {i:02}"),
                format!("Entity {i:02}"),
            ))
            .unwrap();
        ids.push(rec.id);
    }

    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-session");
    // List is ordered newest-first, so ids[14] and ids[13] sit in the top visible row.
    ui.click(cx, ElementId::Name(format!("asset-card-{}", ids[14]).into()));
    ui.click(cx, "assets-drawer-add-link-btn");
    ui.assert_visible(cx, "assets-link-create-form");
    // 14th candidate (ids[0]) must exist inside the scrollable list without a 12-item cap.
    assert!(
        ui.exists(cx, ElementId::Name(format!("assets-link-dst-{}", ids[0]).into())),
        "link form must not hard-cap candidates at 12"
    );

    // Selecting a different asset must reset link_draft_open cleanly.
    ui.click(cx, ElementId::Name(format!("asset-card-{}", ids[13]).into()));
    ui.assert_absent(cx, "assets-link-create-form");
    assert!(!ui.store_read(cx, |s| s.assets.link_draft_open));
}

#[gpui_kit::test]
fn ui_assets_ctrl_shift_multi_select_bulk_bar_and_batch_delete(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};

    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let ext_file = tmp.path().join("ext-keep.md");
    std::fs::write(&ext_file, "# Keep external file").unwrap();

    let session_store = AssetStore::open(&dirs.session_dir, AssetScope::Session).unwrap();
    let _r0 = session_store
        .put(NewAssetInput::inline(AssetKind::Note, "Asset Alpha", "body alpha"))
        .unwrap();
    let _r1 = session_store
        .put(NewAssetInput::external_ref(
            AssetKind::Document,
            "Asset Beta Ext",
            &ext_file,
        ))
        .unwrap();
    let _r2 = session_store
        .put(NewAssetInput::inline(AssetKind::Snippet, "Asset Gamma", "body gamma"))
        .unwrap();
    let mut secret_in = NewAssetInput::inline(AssetKind::Note, "Asset Secret", "token");
    secret_in.sensitivity = Sensitivity::Secret;
    let _r3 = session_store.put(secret_in).unwrap();

    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-session");
    let visible_ids: Vec<String> =
        ui.store_read(cx, |s| s.assets.items.iter().map(|i| i.id.clone()).collect());
    assert_eq!(visible_ids.len(), 4);

    let click_mod = |cx: &mut TestAppContext, id: ElementId, control: bool, shift: bool| {
        let pos = ui.bounds(cx, id).center();
        let modifiers = Modifiers {
            control,
            shift,
            ..Default::default()
        };
        cx.update_window(ui.handle.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            );
            window.render_frame(cx);
        })
        .expect("dispatch modified click");
        ui.render(cx);
    };

    let card = |idx: usize| ElementId::Name(format!("asset-card-{}", visible_ids[idx]).into());

    // 1. Plain click opens detail drawer; bulk action bar stays hidden.
    ui.click(cx, card(0));
    ui.assert_visible(cx, "assets-detail-drawer");
    ui.assert_absent(cx, "assets-bulk-action-bar");

    // 2. Ctrl+Click card(2) upgrades to multi-select {0, 2}, closes single drawer, shows bulk bar + checkboxes.
    click_mod(cx, card(2), true, false);
    ui.assert_absent(cx, "assets-detail-drawer");
    ui.assert_visible(cx, "assets-bulk-action-bar");
    ui.assert_visible(cx, ElementId::Name(format!("asset-check-{}", visible_ids[0]).into()));
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::multi_selection_count), 2);

    // 3. Shift+Click card(3) from anchor card(2) selects range {2, 3}.
    click_mod(cx, card(3), false, true);
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::multi_selection_count), 2);
    assert!(ui.store_read(cx, |s| s.is_asset_selected(&visible_ids[2])));
    assert!(ui.store_read(cx, |s| s.is_asset_selected(&visible_ids[3])));
    assert!(!ui.store_read(cx, |s| s.is_asset_selected(&visible_ids[0])));

    // 4. Switch to List view & use Select All button -> all 4 selected in list view too.
    ui.click(cx, "assets-view-list");
    ui.assert_visible(cx, "assets-bulk-action-bar");
    ui.click(cx, "assets-bulk-select-all");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::multi_selection_count), 4);

    // 5. Bulk Promote promotes 3 Normal assets to Project and skips 1 Secret asset.
    ui.click(cx, "assets-bulk-promote");
    let proj_store = AssetStore::open(&dirs.project_dir, AssetScope::Project).unwrap();
    assert_eq!(proj_store.list(None, None, 20).unwrap().len(), 3);

    // 6. Escape clears multi-selection and hides bulk action bar cleanly.
    ui.press(cx, "escape");
    ui.assert_absent(cx, "assets-bulk-action-bar");
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::multi_selection_count), 0);

    // 7. Shift+Click range in List view & batch delete via unified DeleteConfirmModal.
    let row = |idx: usize| ElementId::Name(format!("asset-row-{}", visible_ids[idx]).into());
    ui.click(cx, row(0));
    click_mod(cx, row(2), false, true);
    assert_eq!(ui.store_read(cx, qioqio_desktop::state::DesktopStore::multi_selection_count), 3);
    ui.click(cx, "assets-bulk-delete");
    ui.assert_visible(cx, "delete-confirm-modal");
    ui.click(cx, "delete-confirm-ok");
    ui.assert_absent(cx, "delete-confirm-modal");
    ui.assert_absent(cx, "assets-bulk-action-bar");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    assert!(
        ext_file.is_file(),
        "external ref source file must remain on disk after batch delete"
    );
}

#[gpui_kit::test]
fn ui_assets_external_ref_remove_only_by_default_and_opt_in_source_file_delete(
    cx: &mut TestAppContext,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let _dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let keep_file = tmp.path().join("ext-keep-default.md");
    let trash_file = tmp.path().join("ext-opt-in-delete.md");
    let managed_file = tmp.path().join("managed-source.md");
    std::fs::write(&keep_file, "keep me").unwrap();
    std::fs::write(&trash_file, "delete me on opt-in").unwrap();
    std::fs::write(&managed_file, "managed copy source").unwrap();

    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-session");

    let keep_rec = ui.store_update(cx, |s| {
        s.import_local_asset(&keep_file, StorageMode::ExternalRef, Sensitivity::Normal)
            .unwrap()
    });
    let trash_rec = ui.store_update(cx, |s| {
        s.import_local_asset(&trash_file, StorageMode::ExternalRef, Sensitivity::Normal)
            .unwrap()
    });
    let managed_rec = ui.store_update(cx, |s| {
        s.import_local_asset(&managed_file, StorageMode::ManagedBlob, Sensitivity::Normal)
            .unwrap()
    });

    // 1. Default unchecked on ExternalRef: shows opt-in toggle, removes link only, preserves file on disk.
    ui.click(cx, ElementId::Name(format!("asset-delete-{}", keep_rec.id).into()));
    ui.assert_visible(cx, "delete-confirm-modal");
    ui.assert_visible(cx, "delete-confirm-source-file-toggle");
    ui.click(cx, "delete-confirm-ok");
    ui.assert_absent(cx, "delete-confirm-modal");
    assert!(keep_file.is_file(), "default remove-link must preserve external source file");

    // 2. Opt-in checked on ExternalRef: deletes asset record AND removes original source file on disk.
    ui.click(cx, ElementId::Name(format!("asset-delete-{}", trash_rec.id).into()));
    ui.assert_visible(cx, "delete-confirm-modal");
    ui.click(cx, "delete-confirm-source-file-toggle");
    ui.click(cx, "delete-confirm-ok");
    ui.assert_absent(cx, "delete-confirm-modal");
    assert!(!trash_file.exists(), "opt-in source file checkbox must remove disk file");

    // 3. ManagedBlob delete modal must NOT show external source-file checkbox and keeps pre-import file.
    ui.click(cx, ElementId::Name(format!("asset-delete-{}", managed_rec.id).into()));
    ui.assert_visible(cx, "delete-confirm-modal");
    ui.assert_absent(cx, "delete-confirm-source-file-toggle");
    ui.click(cx, "delete-confirm-ok");
    assert!(managed_file.is_file(), "managed blob delete must never touch pre-import original");
}

#[gpui_kit::test]
fn ui_assets_default_copy_and_large_file_over_10mb_prompt(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let _dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let small_file = tmp.path().join("small-doc.txt");
    std::fs::write(&small_file, "small body under 10MB").unwrap();

    let large_file = tmp.path().join("big-archive.bin");
    {
        let f = std::fs::File::create(&large_file).unwrap();
        f.set_len(11 * 1024 * 1024).unwrap();
    }

    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-session");

    // 1. Small + large imported together: small imports immediately as ManagedBlob,
    //    large pauses and opens the >10MB choice modal.
    ui.store_update(cx, |s| {
        s.import_local_assets_with_large_file_guard(vec![
            small_file.clone(),
            large_file.clone(),
        ]);
    });
    ui.assert_visible(cx, "assets-large-import-modal");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    assert_eq!(
        ui.store_read(cx, |s| s.assets.items[0].storage_mode),
        StorageMode::ManagedBlob
    );

    // 2. Choosing "Link original" imports the >10MB file as ExternalRef.
    ui.click(cx, "assets-large-import-ref");
    ui.assert_absent(cx, "assets-large-import-modal");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 2);
    assert!(ui.store_read(cx, |s| {
        s.assets
            .items
            .iter()
            .any(|i| i.title == "big-archive.bin" && i.storage_mode == StorageMode::ExternalRef)
    }));

    // 3. Re-importing a >10MB file and choosing "Copy to library" imports it as ManagedBlob.
    let large_copy = tmp.path().join("big-copy.bin");
    {
        let f = std::fs::File::create(&large_copy).unwrap();
        f.set_len(11 * 1024 * 1024).unwrap();
    }
    ui.store_update(cx, |s| {
        s.import_local_assets_with_large_file_guard(vec![large_copy.clone()]);
    });
    ui.assert_visible(cx, "assets-large-import-modal");
    ui.click(cx, "assets-large-import-copy");
    ui.assert_absent(cx, "assets-large-import-modal");
    assert!(ui.store_read(cx, |s| {
        s.assets
            .items
            .iter()
            .any(|i| i.title == "big-copy.bin" && i.storage_mode == StorageMode::ManagedBlob)
    }));

    // 4. Escape dismisses the modal without importing.
    ui.store_update(cx, |s| {
        s.import_local_assets_with_large_file_guard(vec![large_file.clone()]);
    });
    ui.assert_visible(cx, "assets-large-import-modal");
    ui.press(cx, "escape");
    ui.assert_absent(cx, "assets-large-import-modal");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 3);
}

#[gpui_kit::test]
fn ui_assets_3col_rail_all_scope_subtypes_tags_and_m16_toggle(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let mut org_in = NewAssetInput::inline(AssetKind::Entity, "Org One", "");
    org_in.attrs_json.insert("type".to_owned(), json!("org"));
    org_in.tags = vec!["core".to_owned()];
    let org_rec = AssetStore::open(&dirs.global_dir, AssetScope::Global)
        .unwrap()
        .put(org_in)
        .unwrap();

    let mut host_in = NewAssetInput::inline(AssetKind::Entity, "Host Alpha", "");
    host_in.attrs_json.insert("type".to_owned(), json!("host"));
    host_in.tags = vec!["edge".to_owned()];
    let host_rec = AssetStore::open(&dirs.project_dir, AssetScope::Project)
        .unwrap()
        .put(host_in)
        .unwrap();

    let sess_rec = AssetStore::open(&dirs.session_dir, AssetScope::Session)
        .unwrap()
        .put(NewAssetInput::inline(AssetKind::Note, "Scratch", "tmp"))
        .unwrap();

    ui.click(cx, "sb-assets");
    // Default landing is All scope showing items from all 3 layers!
    ui.assert_visible(cx, "assets-left-rail");
    ui.assert_visible(cx, "assets-scope-all");
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", org_rec.id).into()));
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", host_rec.id).into()));
    ui.assert_visible(cx, ElementId::Name(format!("asset-card-{}", sess_rec.id).into()));

    // Dynamic Entity subtype filter & clickable #tag filter in left rail
    ui.click(cx, "assets-subtype-host");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    assert_eq!(ui.store_read(cx, |s| s.assets.items[0].id.clone()), host_rec.id);
    ui.click(cx, "assets-reset-filters");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 3);

    ui.scroll(cx, "assets-left-rail", -400.0);
    ui.click(cx, "assets-tag-core");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    assert_eq!(ui.store_read(cx, |s| s.assets.items[0].id.clone()), org_rec.id);
    ui.click(cx, "assets-reset-filters");

    // Collapsible left rail toggle hides & restores rail
    ui.click(cx, "assets-rail-toggle");
    ui.assert_absent(cx, "assets-left-rail");
    ui.click(cx, "assets-rail-toggle");
    ui.assert_visible(cx, "assets-left-rail");

    // Pinned bottom M16 linkage card: default OFF -> 1-click ON -> toggle Read-Only -> jump to Settings
    ui.assert_visible(cx, "assets-m16-card");
    assert!(!ui.store_read(cx, |s| s.m16_asset_space_status().enabled));
    ui.click(cx, "assets-m16-toggle");
    assert!(ui.store_read(cx, |s| s.m16_asset_space_status().enabled));
    ui.click(cx, "assets-m16-writes-toggle");
    assert!(!ui.store_read(cx, |s| s.m16_asset_space_status().allow_agent_writes));
    ui.click(cx, "assets-m16-settings-btn");
    assert_eq!(ui.store_read(cx, |s| s.primary_mode), PrimaryMode::Settings);
}

#[gpui_kit::test]
fn ui_assets_table_view_attr_filter_subgraph_focus_and_single_delete_key(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let p_store = AssetStore::open(&dirs.project_dir, AssetScope::Project).unwrap();
    let mut n1_in = NewAssetInput::inline(AssetKind::Entity, "Org Root", "");
    n1_in.attrs_json.insert("type".to_owned(), json!("org"));
    n1_in.attrs_json.insert("region".to_owned(), json!("us-west"));
    let n1 = p_store.put(n1_in).unwrap();

    let mut n2_in = NewAssetInput::inline(AssetKind::Entity, "Cluster A", "");
    n2_in.attrs_json.insert("type".to_owned(), json!("cluster"));
    n2_in.attrs_json.insert("region".to_owned(), json!("us-west"));
    let n2 = p_store.put(n2_in).unwrap();

    let mut n3_in = NewAssetInput::inline(AssetKind::Entity, "Unrelated Node", "");
    n3_in.attrs_json.insert("type".to_owned(), json!("cluster"));
    n3_in.attrs_json.insert("region".to_owned(), json!("eu-central"));
    let n3 = p_store.put(n3_in).unwrap();

    p_store
        .link(LinkAssetInput {
            src_id: n1.id.clone(),
            rel: "owns".to_owned(),
            dst_id: n2.id.clone(),
            state: LinkState::Verified,
            evidence_asset_id: None,
            note: String::new(),
        })
        .unwrap();

    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-project");
    ui.click(cx, "assets-view-table");
    assert_eq!(ui.store_read(cx, |s| s.assets.view_mode), AssetViewMode::Table);
    ui.assert_visible(cx, "assets-table-view");
    ui.assert_visible(cx, ElementId::Name(format!("asset-tbl-row-{}", n1.id).into()));

    // Select n1 -> Focus Subgraph -> filters Table down to {n1, n2}, hiding n3
    ui.click(cx, ElementId::Name(format!("asset-tbl-title-{}", n1.id).into()));
    ui.assert_visible(cx, "assets-detail-drawer");
    ui.click(cx, "assets-drawer-focus-btn");
    ui.assert_visible(cx, "assets-focus-banner");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 2);
    ui.assert_absent(cx, ElementId::Name(format!("asset-tbl-row-{}", n3.id).into()));

    // Change hop depth pill & clear focus
    ui.click(cx, "assets-focus-depth-2");
    assert_eq!(ui.store_read(cx, |s| s.assets.focus_max_depth), 2);
    ui.click(cx, "assets-focus-clear-btn");
    ui.assert_absent(cx, "assets-focus-banner");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 3);

    // Clicking a dynamic attribute pill filters by attr:key=value, and clicking Reset clears it
    ui.click(cx, ElementId::Name(format!("tbl-cell-{}-0", n3.id).into()));
    ui.assert_visible(cx, "assets-attr-filter-strip");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 1);
    ui.click(cx, "assets-reset-filters");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 3);

    // Single-item Delete keyboard shortcut opens DeleteConfirmModal directly
    ui.click(cx, ElementId::Name(format!("asset-tbl-title-{}", n3.id).into()));
    ui.press(cx, "delete");
    ui.assert_visible(cx, "delete-confirm-modal");
    ui.click(cx, "delete-confirm-ok");
    ui.assert_absent(cx, "delete-confirm-modal");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 2);
}

#[gpui_kit::test]
fn ui_assets_structured_import_wizard_modal_flow(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ui = UiDriver::launch_empty_thread(cx);
    let _dirs = configure_isolated_asset_scopes(&ui, cx, tmp.path());

    let csv_path = tmp.path().join("records.csv");
    std::fs::write(&csv_path, "name,role,tier\nAlpha,web,1\nBeta,db,2\n").unwrap();

    ui.click(cx, "sb-assets");
    ui.click(cx, "assets-scope-project");
    ui.store_update(cx, |s| {
        s.open_structured_import_wizard(Some(csv_path.clone()));
    });
    ui.assert_visible(cx, "assets-import-wizard-modal");
    ui.click(cx, "assets-import-wizard-run");
    assert_eq!(ui.store_read(cx, |s| s.assets.items.len()), 2);
    ui.click(cx, "assets-import-wizard-close");
    ui.assert_absent(cx, "assets-import-wizard-modal");
}
