//! Integration tests for Milestone M1 Remote Hub & Relay extensions:
//! - `GetHostCatalog`, `ListWorkspaces`, `BrowseHostDir` (sandbox/symlink/sensitive-file filter)
//! - `SearchWorkspaceEntries` (`.gitignore` + `SKILL.md` + `OutboundRedactor`)
//! - Extended `CreateThread`, `SetThreadConfig`, `ResolvePlan`, `RewindThread`
//! - `SubscribeThread` `last_revision` deduplication (direct WS v2 & E2EE Relay v2)
//! - `POST /api/remote/ws-ticket` `Origin` enforcement
//! - Runtime `--web-dist` static binary assets, MIME types, CSP `'wasm-unsafe-eval'`, SPA fallback,
//!   path traversal rejection, and `--no-pwa` behavior.

#[path = "common/ext_mock_bridge.rs"]
mod ext_mock_bridge;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use ext_mock_bridge::{ExtMockBridge, http_raw, send_ws_mux};
use futures::{SinkExt, StreamExt};
use qioqio_daemon::fs_browse::resolve_allowed_roots;
use qioqio_daemon::{
    DeviceRole, E2eeChannel, E2eeEnvelope, E2eeKeypair, E2eeRole, MultiSessionManager,
    RelayHandshakeMsg, RelayHostConfig, RelayServer, RelayServerConfig, RelayV2Wire,
    RemoteBridgeEvent, RemoteDeviceAdminAction, RemoteGitAction, RemoteHubConfig, RemoteHubServer,
    RemoteHubState, RemoteMuxClientMsg, RemoteMuxServerMsg, RemotePairingStore, RemoteQueueAction,
    RemoteScheduleAction, RemoteSearchKind, RemoteUpsertScheduleRequest, connect_ws_auto_tls,
    decode_hex_32, sha256_hex, spawn_relay_host_connector,
};
use tokio_tungstenite::tungstenite::protocol::Message;

#[tokio::test]
async fn ws_ticket_enforces_origin_and_web_dist_serves_binary_and_spa() {
    let dist = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dist.path().join("assets")).unwrap();
    std::fs::write(dist.path().join("index.html"), "<html><body>CUSTOM_SPA</body></html>").unwrap();
    let png_bytes: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0xFF, 0x00];
    std::fs::write(dist.path().join("assets/logo.png"), &png_bytes).unwrap();
    std::fs::write(dist.path().join("assets/shiki.wasm"), [0x00, 0x61, 0x73, 0x6D]).unwrap();

    // 1. Direct RemoteHubServer with web_dist_dir + allowed_origins
    let pairing = Arc::new(RemotePairingStore::new());
    let (_, token) = pairing.provision_device("Laptop", DeviceRole::Admin).unwrap();
    let mut cfg = RemoteHubConfig::loopback(0);
    cfg.web_dist_dir = Some(dist.path().to_path_buf());
    cfg.allowed_origins = HashSet::from(["https://app.example.com".to_owned()]);
    let hub_state = RemoteHubState::with_components(
        Arc::new(MultiSessionManager::new()),
        Arc::clone(&pairing),
        cfg,
        None,
        None,
    );
    let hub = RemoteHubServer::bind(Arc::clone(&hub_state)).await.unwrap();
    let hub_addr = hub.local_addr();
    let hub_task = tokio::spawn(async move { hub.serve().await });

    // Origin check on POST /api/remote/ws-ticket
    let auth_val = format!("Bearer {token}");
    let (st_bad, _, body_bad) = http_raw(
        hub_addr,
        "POST",
        "/api/remote/ws-ticket",
        &[("Origin", "https://evil.example.com"), ("Authorization", &auth_val)],
        "",
    )
    .await;
    assert_eq!(st_bad, 403);
    assert!(String::from_utf8_lossy(&body_bad).contains("forbidden_origin"));

    let (st_ok, _, body_ok) = http_raw(
        hub_addr,
        "POST",
        "/api/remote/ws-ticket",
        &[("Origin", "https://app.example.com"), ("Authorization", &auth_val)],
        "",
    )
    .await;
    assert_eq!(st_ok, 200);
    assert!(String::from_utf8_lossy(&body_ok).contains("ticket"));

    // Static web_dist checks on Hub
    let (st_root, hdr_root, b_root) = http_raw(hub_addr, "GET", "/", &[], "").await;
    assert_eq!(st_root, 200);
    assert!(hdr_root.contains("'wasm-unsafe-eval'"));
    assert_eq!(String::from_utf8_lossy(&b_root), "<html><body>CUSTOM_SPA</body></html>");

    let (st_png, hdr_png, b_png) = http_raw(hub_addr, "GET", "/assets/logo.png", &[], "").await;
    assert_eq!(st_png, 200);
    assert!(hdr_png.contains("Content-Type: image/png"));
    assert!(hdr_png.contains("immutable"));
    assert_eq!(b_png, png_bytes);

    let (st_wasm, hdr_wasm, _) = http_raw(hub_addr, "GET", "/assets/shiki.wasm", &[], "").await;
    assert_eq!(st_wasm, 200);
    assert!(hdr_wasm.contains("Content-Type: application/wasm"));

    let (st_spa, _, b_spa) = http_raw(hub_addr, "GET", "/threads/abc-123", &[], "").await;
    assert_eq!(st_spa, 200);
    assert_eq!(String::from_utf8_lossy(&b_spa), "<html><body>CUSTOM_SPA</body></html>");

    let (st_miss_asset, _, _) = http_raw(hub_addr, "GET", "/assets/missing.js", &[], "").await;
    assert_eq!(st_miss_asset, 404);

    let (st_trav, _, _) = http_raw(hub_addr, "GET", "/assets/../../etc/passwd", &[], "").await;
    assert!(st_trav == 400 || st_trav == 404);

    hub_state.trigger_shutdown();
    let _ = hub_task.await;

    // 2. RelayServer with web_dist_dir + serve_pwa=false
    let relay = RelayServer::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        RelayServerConfig {
            serve_pwa: false,
            web_dist_dir: Some(dist.path().to_path_buf()),
            ..RelayServerConfig::default()
        },
    )
    .await
    .unwrap();
    let relay_addr = relay.local_addr();
    let relay_sd = relay.shutdown_handle();
    let relay_task = tokio::spawn(async move { relay.serve().await });

    let (st_r_root, _, _) = http_raw(relay_addr, "GET", "/", &[], "").await;
    assert_eq!(st_r_root, 404);
    let (st_r_health, _, b_r_health) =
        http_raw(relay_addr, "GET", "/api/relay/health", &[], "").await;
    assert_eq!(st_r_health, 200);
    assert!(String::from_utf8_lossy(&b_r_health).contains("\"serve_pwa\":false"));

    let _ = relay_sd.send(true);
    let _ = relay_task.await;
}

#[tokio::test]
async fn direct_and_relay_mux_support_catalog_browse_lifecycle_and_last_revision_dedup() {
    let outer = tempfile::tempdir().unwrap();
    let allowed = outer.path().join("workspace");
    let outside = outer.path().join("outside");
    std::fs::create_dir_all(allowed.join("subrepo/.git")).unwrap();
    std::fs::create_dir_all(allowed.join(".ssh")).unwrap();
    std::fs::create_dir_all(allowed.join("src")).unwrap();
    std::fs::write(allowed.join("src/app.rs"), "pub fn run() {}").unwrap();
    std::fs::write(allowed.join(".env"), "SECRET=abc").unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, allowed.join("bad_link")).unwrap();

    let allowed_roots = resolve_allowed_roots(&[allowed.to_string_lossy().into_owned()], &[]);
    let bridge = ExtMockBridge::new(allowed_roots, allowed.clone());
    let pairing = Arc::new(RemotePairingStore::new());
    let (_, viewer_tok) = pairing.provision_device("ViewerTab", DeviceRole::Viewer).unwrap();
    let (op_view, op_tok) = pairing.provision_device("OpPhone", DeviceRole::Operator).unwrap();

    let hub_state = RemoteHubState::with_components(
        Arc::new(MultiSessionManager::new()),
        Arc::clone(&pairing),
        RemoteHubConfig::loopback(0),
        None,
        Some(bridge.clone()),
    );
    let hub = RemoteHubServer::bind(Arc::clone(&hub_state)).await.unwrap();
    let hub_addr = hub.local_addr();
    let hub_task = tokio::spawn(async move { hub.serve().await });

    // Viewer checks
    let (v_ticket, _) = pairing.mint_ws_ticket(&viewer_tok).unwrap();
    let mut ws_v = connect_ws_auto_tls(&format!("ws://{hub_addr}/api/remote/v2/ws?ticket={v_ticket}"))
        .await
        .unwrap();
    let _ = ws_v.next().await.unwrap().unwrap(); // AuthOk

    let cat_resp = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::GetHostCatalog {
            req_id: "c1".to_owned(),
        },
    )
    .await;
    match cat_resp {
        RemoteMuxServerMsg::HostCatalog { catalog, .. } => {
            assert_eq!(catalog.default_scenario, "minimal");
            assert!(catalog.scenarios.iter().any(|s| s.id == "code-audit"));
            assert_eq!(catalog.work_modes, vec!["act", "plan", "auto"]);
        }
        other => panic!("expected HostCatalog, got {other:?}"),
    }

    let browse_denied = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::BrowseHostDir {
            req_id: "b0".to_owned(),
            path: None,
        },
    )
    .await;
    assert!(matches!(
        browse_denied,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"
    ));

    let search_redacted = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::SearchWorkspaceEntries {
            req_id: "s-red".to_owned(),
            thread_id: "secret-leak-test".to_owned(),
            query: String::new(),
            kind: RemoteSearchKind::File,
            limit: 40,
        },
    )
    .await;
    let serialized_search = serde_json::to_string(&search_redacted).unwrap();
    assert!(!serialized_search.contains("SecretTokenValue1234567890"));
    assert!(serialized_search.contains("[REDACTED_KEY]"));

    // Operator checks over Direct WS v2
    let (op_ticket, _) = pairing.mint_ws_ticket(&op_tok).unwrap();
    let mut ws_op = connect_ws_auto_tls(&format!("ws://{hub_addr}/api/remote/v2/ws?ticket={op_ticket}"))
        .await
        .unwrap();
    let _ = ws_op.next().await.unwrap().unwrap(); // AuthOk

    let ws_list = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::ListWorkspaces {
            req_id: "lw1".to_owned(),
        },
    )
    .await;
    assert!(matches!(
        ws_list,
        RemoteMuxServerMsg::Workspaces { ref allowed_roots, .. } if allowed_roots.len() == 1
    ));

    let browse_ok = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::BrowseHostDir {
            req_id: "b1".to_owned(),
            path: None,
        },
    )
    .await;
    match browse_ok {
        RemoteMuxServerMsg::HostDirListing { entries, .. } => {
            assert_eq!(entries.len(), 2); // src and subrepo (.ssh and bad_link hidden)
            assert!(entries.iter().any(|e| e.name == "subrepo" && e.is_git_repo));
        }
        other => panic!("expected HostDirListing, got {other:?}"),
    }

    let browse_esc = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::BrowseHostDir {
            req_id: "b2".to_owned(),
            path: Some(allowed.join("bad_link").to_string_lossy().into_owned()),
        },
    )
    .await;
    assert!(matches!(
        browse_esc,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "unauthorized"
    ));

    // SubscribeThread last_revision deduplication on Direct WS v2
    let sub_fresh = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::SubscribeThread {
            req_id: "sub1".to_owned(),
            thread_id: "thread-1".to_owned(),
            last_revision: 0,
        },
    )
    .await;
    assert!(matches!(
        sub_fresh,
        RemoteMuxServerMsg::ThreadSnapshot { ref snapshot, .. } if snapshot.thread.revision == 7
    ));

    let sub_same = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::SubscribeThread {
            req_id: "sub2".to_owned(),
            thread_id: "thread-1".to_owned(),
            last_revision: 7,
        },
    )
    .await;
    assert!(matches!(
        sub_same,
        RemoteMuxServerMsg::Ack { ref req_id, ok: true } if req_id == "sub2"
    ));

    // SetThreadConfig, ResolvePlan, RewindThread, CreateThread
    let set_cfg = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::SetThreadConfig {
            req_id: "cfg1".to_owned(),
            thread_id: "thread-1".to_owned(),
            scenario: Some("code-audit".to_owned()),
            work_mode: Some("plan".to_owned()),
            model_id: None,
            agent_backend: None,
            reasoning_effort: Some("max".to_owned()),
        },
    )
    .await;
    assert!(matches!(set_cfg, RemoteMuxServerMsg::Ack { ok: true, .. }));

    // Now revision is 8 -> SubscribeThread with last_revision=7 returns updated snapshot!
    let sub_stale = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::SubscribeThread {
            req_id: "sub3".to_owned(),
            thread_id: "thread-1".to_owned(),
            last_revision: 7,
        },
    )
    .await;
    match sub_stale {
        RemoteMuxServerMsg::ThreadSnapshot { snapshot, .. } => {
            assert_eq!(snapshot.thread.revision, 8);
            assert_eq!(snapshot.thread.scenario, "code-audit");
            assert_eq!(snapshot.thread.work_mode, "plan");
            assert_eq!(snapshot.thread.reasoning_effort, "max");
        }
        other => panic!("expected updated ThreadSnapshot, got {other:?}"),
    }

    let plan_ack = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::ResolvePlan {
            req_id: "rp1".to_owned(),
            thread_id: "thread-1".to_owned(),
            card_id: "plan-1".to_owned(),
            approve: true,
        },
    )
    .await;
    assert!(matches!(plan_ack, RemoteMuxServerMsg::Ack { ok: true, .. }));
    assert_eq!(
        bridge.plan_resolutions.lock().unwrap().as_slice(),
        &[("thread-1".to_owned(), "plan-1".to_owned(), true)]
    );

    let rewind_ack = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::RewindThread {
            req_id: "rw1".to_owned(),
            thread_id: "thread-1".to_owned(),
            target_message_id: "msg-1".to_owned(),
            revert_files: true,
        },
    )
    .await;
    assert!(matches!(rewind_ack, RemoteMuxServerMsg::Ack { ok: true, .. }));
    assert_eq!(
        bridge.rewinds.lock().unwrap().as_slice(),
        &[("thread-1".to_owned(), "msg-1".to_owned(), true)]
    );

    let create_resp = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::CreateThread {
            req_id: "ct1".to_owned(),
            project_id: Some("proj-1".to_owned()),
            title: Some("Audit".to_owned()),
            initial_prompt: None,
            scenario: Some("code-audit".to_owned()),
            work_mode: Some("plan".to_owned()),
            model_id: Some("claude-sonnet-4-5".to_owned()),
            agent_backend: Some("native".to_owned()),
            use_git_worktree: true,
            workdir_override: Some(allowed.to_string_lossy().into_owned()),
        },
    )
    .await;
    assert!(matches!(
        create_resp,
        RemoteMuxServerMsg::ThreadCreated { ref thread, .. }
            if thread.scenario == "code-audit" && thread.work_mode == "plan"
    ));
    // Consume the follow-up ThreadSnapshot pushed right after ThreadCreated.
    let pushed_snap = match ws_op.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str::<RemoteMuxServerMsg>(t.as_str()).unwrap(),
        other => panic!("expected pushed ThreadSnapshot, got {other:?}"),
    };
    assert!(matches!(pushed_snap, RemoteMuxServerMsg::ThreadSnapshot { .. }));

    // Wave 1 RPCs: UpdateThreadMeta, ManageQueue, DismissErrorBanner, ListPendingApprovals (redacted), DeleteThread
    let meta_ack = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::UpdateThreadMeta {
            req_id: "meta1".to_owned(),
            thread_id: "thread-created".to_owned(),
            title: Some("Renamed Audit".to_owned()),
            pinned: Some(true),
            archived: Some(false),
        },
    )
    .await;
    assert!(matches!(meta_ack, RemoteMuxServerMsg::Ack { ok: true, .. }));

    let q_ack = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::ManageQueue {
            req_id: "q1".to_owned(),
            thread_id: "thread-1".to_owned(),
            action: RemoteQueueAction::SendNow,
            msg_id: Some("qm-1".to_owned()),
        },
    )
    .await;
    assert!(matches!(q_ack, RemoteMuxServerMsg::Ack { ok: true, .. }));

    let banner_ack = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::DismissErrorBanner {
            req_id: "eb1".to_owned(),
            thread_id: "thread-1".to_owned(),
            banner_id: "err-1".to_owned(),
        },
    )
    .await;
    assert!(matches!(banner_ack, RemoteMuxServerMsg::Ack { ok: true, .. }));

    let pending_resp = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::ListPendingApprovals {
            req_id: "pa1".to_owned(),
        },
    )
    .await;
    let pending_serialized = serde_json::to_string(&pending_resp).unwrap();
    assert!(!pending_serialized.contains("SecretTokenValue1234567890"));
    assert!(pending_serialized.contains("[REDACTED_KEY]"));

    let del_denied = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::DeleteThread {
            req_id: "del0".to_owned(),
            thread_id: "thread-created".to_owned(),
        },
    )
    .await;
    assert!(matches!(
        del_denied,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"
    ));

    let del_ok = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::DeleteThread {
            req_id: "del1".to_owned(),
            thread_id: "thread-created".to_owned(),
        },
    )
    .await;
    assert!(matches!(del_ok, RemoteMuxServerMsg::Ack { ok: true, .. }));

    // Wave 2 Right Dock: sandboxed files block .env/traversal, Git Commit is Admin-only
    let files_resp = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::ListThreadFiles {
            req_id: "f1".to_owned(),
            thread_id: "thread-1".to_owned(),
            rel_dir: None,
        },
    )
    .await;
    match files_resp {
        RemoteMuxServerMsg::ThreadFiles { entries, .. } => {
            assert!(entries.iter().any(|e| e.name == "src" && e.is_dir));
            assert!(!entries.iter().any(|e| e.name == ".env" || e.name == ".ssh"));
        }
        other => panic!("expected ThreadFiles, got {other:?}"),
    }

    let read_ok = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::ReadThreadFile {
            req_id: "rf1".to_owned(),
            thread_id: "thread-1".to_owned(),
            rel_path: "src/app.rs".to_owned(),
        },
    )
    .await;
    assert!(matches!(
        read_ok,
        RemoteMuxServerMsg::ThreadFileContent { ref file, .. }
            if file.language == "rust" && file.content.contains("pub fn run()")
    ));

    let read_env_blocked = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::ReadThreadFile {
            req_id: "rf2".to_owned(),
            thread_id: "thread-1".to_owned(),
            rel_path: ".env".to_owned(),
        },
    )
    .await;
    assert!(matches!(
        read_env_blocked,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "unauthorized"
    ));

    let commit_denied_op = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::GitThreadAction {
            req_id: "gc1".to_owned(),
            thread_id: "thread-1".to_owned(),
            action: RemoteGitAction::Commit,
            path: None,
            message: Some("test commit".to_owned()),
            branch: None,
            stage_all_if_none: true,
        },
    )
    .await;
    assert!(matches!(
        commit_denied_op,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"
    ));

    let stage_ok_op = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::GitThreadAction {
            req_id: "gs1".to_owned(),
            thread_id: "thread-1".to_owned(),
            action: RemoteGitAction::StageFile,
            path: Some("src/app.rs".to_owned()),
            message: None,
            branch: None,
            stage_all_if_none: false,
        },
    )
    .await;
    assert!(matches!(stage_ok_op, RemoteMuxServerMsg::ThreadGitStatus { .. }));
    // Consume pushed ThreadSnapshot after git_thread_action.
    let _ = ws_op.next().await.unwrap().unwrap();

    // Wave 3 Schedules & Settings: Viewer can read; Operator cannot mutate (Admin-only)
    let sched_list = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::ListSchedules {
            req_id: "sc1".to_owned(),
        },
    )
    .await;
    assert!(matches!(sched_list, RemoteMuxServerMsg::SchedulesSnapshot { .. }));

    let settings_view = send_ws_mux(
        &mut ws_v,
        &RemoteMuxClientMsg::GetSettingsOverview {
            req_id: "st1".to_owned(),
        },
    )
    .await;
    assert!(matches!(
        settings_view,
        RemoteMuxServerMsg::SettingsOverview { ref overview, .. }
            if overview.paired_devices.len() >= 2
    ));

    let op_upsert_denied = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::UpsertSchedule {
            req_id: "sc2".to_owned(),
            schedule: RemoteUpsertScheduleRequest {
                title: "Blocked".to_owned(),
                prompt: "echo hi".to_owned(),
                trigger_kind: "interval".to_owned(),
                trigger_expr: "30m".to_owned(),
                enabled: true,
                ..RemoteUpsertScheduleRequest::default()
            },
        },
    )
    .await;
    assert!(matches!(
        op_upsert_denied,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"
    ));

    let op_toggle_mod_denied = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::ToggleModule {
            req_id: "tm1".to_owned(),
            module_id: "m04_state_blackboard".to_owned(),
            scope: None,
            project_id: None,
            thread_id: None,
        },
    )
    .await;
    assert!(matches!(
        op_toggle_mod_denied,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"
    ));

    let op_sched_act_denied = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::ScheduleAction {
            req_id: "sa1".to_owned(),
            schedule_id: "sched-1".to_owned(),
            action: RemoteScheduleAction::Delete,
        },
    )
    .await;
    assert!(matches!(
        op_sched_act_denied,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"
    ));

    let op_revoke_denied = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::ManagePairedDevice {
            req_id: "md1".to_owned(),
            action: RemoteDeviceAdminAction::RevokeDevice,
            target_id: op_view.device_id.clone(),
            role: None,
        },
    )
    .await;
    assert!(matches!(
        op_revoke_denied,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"
    ));

    // Wave 4 Web Terminal: strictly Admin ONLY; Operator & Viewer rejected; Admin gets redacted output & disconnect cleanup
    let op_term_denied = send_ws_mux(
        &mut ws_op,
        &RemoteMuxClientMsg::TerminalOpen {
            req_id: "tm-op".to_owned(),
            thread_id: "thread-1".to_owned(),
            cols: 80,
            rows: 24,
        },
    )
    .await;
    assert!(matches!(
        op_term_denied,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"
    ));

    let (_, admin_tok) = pairing.provision_device("AdminDesk", DeviceRole::Admin).unwrap();
    let (admin_ticket, _) = pairing.mint_ws_ticket(&admin_tok).unwrap();
    let mut ws_admin =
        connect_ws_auto_tls(&format!("ws://{hub_addr}/api/remote/v2/ws?ticket={admin_ticket}"))
            .await
            .unwrap();
    let _ = ws_admin.next().await.unwrap().unwrap(); // AuthOk

    let opened = send_ws_mux(
        &mut ws_admin,
        &RemoteMuxClientMsg::TerminalOpen {
            req_id: "tm-adm".to_owned(),
            thread_id: "thread-1".to_owned(),
            cols: 100,
            rows: 30,
        },
    )
    .await;
    let term_id = match opened {
        RemoteMuxServerMsg::TerminalOpened { terminal_id, .. } => terminal_id,
        other => panic!("expected TerminalOpened, got {other:?}"),
    };
    // Initial banner emitted during terminal_open must arrive redacted ONLY on admin socket!
    let banner_frame = match ws_admin.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str::<RemoteMuxServerMsg>(t.as_str()).unwrap(),
        other => panic!("expected TerminalOutput banner, got {other:?}"),
    };
    let banner_str = serde_json::to_string(&banner_frame).unwrap();
    assert!(!banner_str.contains("SecretTokenValue1234567890"));
    assert!(banner_str.contains("[REDACTED_KEY]"));

    let resize_ack = send_ws_mux(
        &mut ws_admin,
        &RemoteMuxClientMsg::TerminalResize {
            req_id: "tm-rs".to_owned(),
            terminal_id: term_id.clone(),
            cols: 120,
            rows: 32,
        },
    )
    .await;
    assert!(matches!(resize_ack, RemoteMuxServerMsg::Ack { ok: true, .. }));
    // Subsequent live output containing secret must also arrive redacted!
    let _ = bridge.events_tx.send(RemoteBridgeEvent::TerminalOutput {
        terminal_id: term_id.clone(),
        data: "export KEY=sk-proj-SecretTokenValue1234567890\n".to_owned(),
    });
    let out_frame = match ws_admin.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str::<RemoteMuxServerMsg>(t.as_str()).unwrap(),
        other => panic!("expected TerminalOutput, got {other:?}"),
    };
    let out_str = serde_json::to_string(&out_frame).unwrap();
    assert!(!out_str.contains("SecretTokenValue1234567890"));
    assert!(out_str.contains("[REDACTED_KEY]"));

    // Closing Admin socket must automatically kill its open PTY!
    let _ = ws_admin.close(None).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        bridge.closed_terminals.lock().unwrap().iter().any(|id| id == &term_id),
        "disconnecting admin peer must close its open PTY"
    );

    // Also verify E2EE Relay v2 executes SubscribeThread last_revision=8 dedup identically!
    let relay = RelayServer::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let relay_addr = relay.local_addr();
    let relay_sd = relay.shutdown_handle();
    let relay_task = tokio::spawn(async move { relay.serve().await });

    let host_id = "host-ext-test";
    let host_secret = E2eeChannel::random_hex_token().unwrap();
    let relay_handle = spawn_relay_host_connector(
        Arc::clone(&hub_state),
        RelayHostConfig {
            relay_url: format!("http://{relay_addr}"),
            host_id: host_id.to_owned(),
            host_secret,
        },
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    let mut r_ws = connect_ws_auto_tls(&format!(
        "ws://{relay_addr}/relay/v2/{host_id}?role=client&peer_id=p-ext"
    ))
    .await
    .unwrap();
    let _ = r_ws.next().await.unwrap(); // HostOnline
    let kp = E2eeKeypair::generate().unwrap();
    let hello = RelayV2Wire::Forward {
        peer_id: String::new(),
        payload: serde_json::to_value(RelayHandshakeMsg::ClientHello {
            mode: "device".to_owned(),
            client_pub_b64: kp.public_b64(),
            pair_id: None,
            device_id: Some(op_view.device_id.clone()),
        })
        .unwrap(),
    };
    r_ws.send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
        .await
        .unwrap();
    let host_pub = loop {
        if let Some(Ok(Message::Text(t))) = r_ws.next().await
            && let Ok(RelayV2Wire::Forward { payload, .. }) = serde_json::from_str(&t)
            && let Ok(RelayHandshakeMsg::HostHello { host_pub_b64, .. }) =
                serde_json::from_value(payload)
        {
            break host_pub_b64;
        }
    };
    let psk = decode_hex_32(&sha256_hex(op_tok.as_bytes())).unwrap();
    let (ch, _) = kp
        .derive_channel_from_b64_with_psk(&host_pub, Some(&psk), host_id, E2eeRole::Client)
        .unwrap();

    for msg in [
        RemoteMuxClientMsg::AuthVerify {
            device_token: op_tok.clone(),
        },
        RemoteMuxClientMsg::SubscribeThread {
            req_id: "r-dedup".to_owned(),
            thread_id: "thread-1".to_owned(),
            last_revision: 8,
        },
    ] {
        let env = ch.encrypt(&serde_json::to_vec(&msg).unwrap()).unwrap();
        let wire = RelayV2Wire::Forward {
            peer_id: String::new(),
            payload: serde_json::to_value(env).unwrap(),
        };
        r_ws.send(Message::Text(serde_json::to_string(&wire).unwrap().into()))
            .await
            .unwrap();
    }

    let mut received = Vec::new();
    while received.len() < 2 {
        if let Some(Ok(Message::Text(t))) =
            tokio::time::timeout(Duration::from_secs(3), r_ws.next())
                .await
                .unwrap()
            && let Ok(RelayV2Wire::Forward { payload, .. }) = serde_json::from_str(&t)
            && let Ok(env) = serde_json::from_value::<E2eeEnvelope>(payload)
            && let Ok(plain) = ch.decrypt(&env)
        {
            received.push(serde_json::from_slice::<RemoteMuxServerMsg>(&plain).unwrap());
        }
    }
    assert!(matches!(received[0], RemoteMuxServerMsg::AuthOk { .. }));
    assert!(matches!(
        received[1],
        RemoteMuxServerMsg::Ack { ref req_id, ok: true } if req_id == "r-dedup"
    ));

    relay_handle.stop();
    hub_state.trigger_shutdown();
    let _ = relay_sd.send(true);
    let _ = relay_task.await;
    let _ = hub_task.await;
}
