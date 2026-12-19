//! Integration tests for Milestone M1 Remote Hub & Relay extensions:
//! - `GetHostCatalog`, `ListWorkspaces`, `BrowseHostDir` (sandbox/symlink/sensitive-file filter)
//! - `SearchWorkspaceEntries` (`.gitignore` + `SKILL.md` + `OutboundRedactor`)
//! - Extended `CreateThread`, `SetThreadConfig`, `ResolvePlan`, `RewindThread`
//! - `SubscribeThread` `last_revision` deduplication (direct WS v2 & E2EE Relay v2)
//! - `POST /api/remote/ws-ticket` `Origin` enforcement
//! - Runtime `--web-dist` static binary assets, MIME types, CSP `'wasm-unsafe-eval'`, SPA fallback,
//!   path traversal rejection, and `--no-pwa` behavior.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use qioqio_daemon::fs_browse::{browse_host_dir, resolve_allowed_roots, search_workspace_entries};
use qioqio_daemon::{
    DaemonError, DaemonResult, DeviceRole, E2eeChannel, E2eeEnvelope, E2eeKeypair, E2eeRole,
    HostDirListing, MultiSessionManager, RelayHandshakeMsg, RelayHostConfig, RelayServer,
    RelayServerConfig, RelayV2Wire, RemoteAgentOption, RemoteApprovalDecision, RemoteBridgeEvent,
    RemoteCreateThreadRequest, RemoteHostCatalog, RemoteHubConfig, RemoteHubServer, RemoteHubState,
    RemoteModelOption, RemoteMuxClientMsg, RemoteMuxServerMsg, RemotePairingStore,
    RemoteProjectSummary, RemoteSearchKind, RemoteThreadSnapshot, RemoteThreadSummary,
    RemoteTimelineItem, RemoteWorkspaceBridge, RemoteWorkspaceEntry, RemoteWorkspaceEntryKind,
    connect_ws_auto_tls, decode_hex_32, default_host_catalog, sha256_hex,
    spawn_relay_host_connector,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::protocol::Message;

async fn http_raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> (u16, String, Vec<u8>) {
    let mut sock = TcpStream::connect(addr).await.expect("tcp connect");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n");
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    req.push_str(body);
    sock.write_all(req.as_bytes()).await.unwrap();
    sock.flush().await.unwrap();

    let mut raw = Vec::new();
    sock.read_to_end(&mut raw).await.unwrap();
    let split_pos = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let head = String::from_utf8_lossy(&raw[..split_pos]).into_owned();
    let body_bytes = raw[split_pos + 4..].to_vec();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head, body_bytes)
}

struct ExtMockBridge {
    allowed_roots: Vec<PathBuf>,
    workspace_root: PathBuf,
    threads: Mutex<Vec<RemoteThreadSnapshot>>,
    plan_resolutions: Mutex<Vec<(String, String, bool)>>,
    rewinds: Mutex<Vec<(String, String, bool)>>,
    events_tx: broadcast::Sender<RemoteBridgeEvent>,
}

impl ExtMockBridge {
    fn new(allowed_roots: Vec<PathBuf>, workspace_root: PathBuf) -> Arc<Self> {
        let (events_tx, _) = broadcast::channel(32);
        let snap = RemoteThreadSnapshot {
            thread: RemoteThreadSummary {
                id: "thread-1".to_owned(),
                project_id: "proj-1".to_owned(),
                project_name: "demo".to_owned(),
                title: "Initial".to_owned(),
                status: "idle".to_owned(),
                model_id: "claude-sonnet-4-5".to_owned(),
                agent_backend: "QioQio".to_owned(),
                work_mode: "act".to_owned(),
                updated_at: "12:00".to_owned(),
                last_activity_ms: 1_700_000_000_000,
                pending_approval_count: 0,
                diff_added: 0,
                diff_removed: 0,
                is_streaming: false,
                revision: 7,
                scenario: "minimal".to_owned(),
            },
            timeline: vec![
                RemoteTimelineItem::UserMessage {
                    id: "msg-1".to_owned(),
                    text: "hello".to_owned(),
                    timestamp: "12:00".to_owned(),
                },
                RemoteTimelineItem::ProposedPlanCard {
                    id: "plan-1".to_owned(),
                    title: "Refactor".to_owned(),
                    markdown: "Step 1".to_owned(),
                    status: "pending".to_owned(),
                },
            ],
            diffs: Vec::new(),
        };
        Arc::new(Self {
            allowed_roots,
            workspace_root,
            threads: Mutex::new(vec![snap]),
            plan_resolutions: Mutex::new(Vec::new()),
            rewinds: Mutex::new(Vec::new()),
            events_tx,
        })
    }
}

#[qioqio_daemon::async_trait]
impl RemoteWorkspaceBridge for ExtMockBridge {
    async fn list_projects(&self) -> Vec<RemoteProjectSummary> {
        vec![RemoteProjectSummary {
            id: "proj-1".to_owned(),
            name: "demo".to_owned(),
            root_path: self.workspace_root.to_string_lossy().into_owned(),
            default_branch: "main".to_owned(),
            is_remote: false,
        }]
    }

    async fn list_threads(&self) -> Vec<RemoteThreadSummary> {
        self.threads
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.thread.clone())
            .collect()
    }

    async fn get_thread_snapshot(&self, thread_id: &str) -> Option<RemoteThreadSnapshot> {
        self.threads
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.thread.id == thread_id)
            .cloned()
    }

    async fn create_thread(
        &self,
        req: RemoteCreateThreadRequest,
    ) -> DaemonResult<RemoteThreadSummary> {
        let summary = RemoteThreadSummary {
            id: "thread-created".to_owned(),
            project_id: req.project_id.unwrap_or_else(|| "proj-1".to_owned()),
            project_name: "demo".to_owned(),
            title: req.title.unwrap_or_else(|| "New thread".to_owned()),
            status: "idle".to_owned(),
            model_id: req.model_id.unwrap_or_else(|| "claude-sonnet-4-5".to_owned()),
            agent_backend: req.agent_backend.unwrap_or_else(|| "native".to_owned()),
            work_mode: req.work_mode.unwrap_or_else(|| "act".to_owned()),
            updated_at: "12:05".to_owned(),
            last_activity_ms: 1_700_000_000_100,
            pending_approval_count: 0,
            diff_added: 0,
            diff_removed: 0,
            is_streaming: false,
            revision: 1,
            scenario: req.scenario.unwrap_or_else(|| "minimal".to_owned()),
        };
        self.threads.lock().unwrap().push(RemoteThreadSnapshot {
            thread: summary.clone(),
            timeline: Vec::new(),
            diffs: Vec::new(),
        });
        Ok(summary)
    }

    async fn send_prompt(&self, _thread_id: &str, _prompt: String) -> DaemonResult<()> {
        Ok(())
    }

    async fn resolve_approval(
        &self,
        _thread_id: &str,
        _card_id: &str,
        _decision: RemoteApprovalDecision,
    ) -> DaemonResult<()> {
        Ok(())
    }

    async fn answer_question(
        &self,
        _thread_id: &str,
        _card_id: &str,
        _selected_ids: Vec<String>,
        _custom_note: String,
    ) -> DaemonResult<()> {
        Ok(())
    }

    async fn cancel_turn(&self, _thread_id: &str) -> DaemonResult<()> {
        Ok(())
    }

    async fn compact_thread(&self, _thread_id: &str) -> DaemonResult<()> {
        Ok(())
    }

    async fn list_workspaces(&self) -> (Vec<RemoteProjectSummary>, Vec<String>) {
        let projects = self.list_projects().await;
        let roots = self
            .allowed_roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        (projects, roots)
    }

    async fn browse_host_dir(&self, path: Option<String>) -> DaemonResult<HostDirListing> {
        browse_host_dir(path.as_deref(), &self.allowed_roots)
    }

    async fn search_workspace_entries(
        &self,
        thread_id: &str,
        query: &str,
        kind: RemoteSearchKind,
        limit: usize,
    ) -> DaemonResult<Vec<RemoteWorkspaceEntry>> {
        if thread_id == "secret-leak-test" {
            return Ok(vec![RemoteWorkspaceEntry {
                kind: RemoteWorkspaceEntryKind::File,
                name: "notes.txt".to_owned(),
                description: "sk-proj-SecretTokenValue1234567890".to_owned(),
                source: "txt".to_owned(),
            }]);
        }
        search_workspace_entries(&self.workspace_root, query, kind, limit, None)
    }

    async fn get_host_catalog(&self) -> RemoteHostCatalog {
        let mut cat = default_host_catalog();
        cat.models.push(RemoteModelOption {
            id: "claude-sonnet-4-5".to_owned(),
            label: "Claude Sonnet 4.5".to_owned(),
            provider: "anthropic".to_owned(),
            agent_backend: Some("native".to_owned()),
        });
        cat.agents = vec![RemoteAgentOption {
            id: "native".to_owned(),
            label: "QioQio".to_owned(),
            available: true,
        }];
        cat
    }

    async fn set_thread_config(
        &self,
        thread_id: &str,
        scenario: Option<String>,
        work_mode: Option<String>,
        model_id: Option<String>,
        agent_backend: Option<String>,
    ) -> DaemonResult<RemoteThreadSummary> {
        let mut guard = self.threads.lock().unwrap();
        let snap = guard
            .iter_mut()
            .find(|s| s.thread.id == thread_id)
            .ok_or_else(|| DaemonError::InvalidTarget("thread not found".to_owned()))?;
        if let Some(sc) = scenario {
            snap.thread.scenario = sc;
        }
        if let Some(wm) = work_mode {
            snap.thread.work_mode = wm;
        }
        if let Some(m) = model_id {
            snap.thread.model_id = m;
        }
        if let Some(ab) = agent_backend {
            snap.thread.agent_backend = ab;
        }
        snap.thread.revision += 1;
        Ok(snap.thread.clone())
    }

    async fn resolve_plan(
        &self,
        thread_id: &str,
        card_id: &str,
        approve: bool,
    ) -> DaemonResult<()> {
        self.plan_resolutions
            .lock()
            .unwrap()
            .push((thread_id.to_owned(), card_id.to_owned(), approve));
        Ok(())
    }

    async fn rewind_thread(
        &self,
        thread_id: &str,
        target_message_id: &str,
        revert_files: bool,
    ) -> DaemonResult<()> {
        self.rewinds.lock().unwrap().push((
            thread_id.to_owned(),
            target_message_id.to_owned(),
            revert_files,
        ));
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<RemoteBridgeEvent> {
        self.events_tx.subscribe()
    }
}

async fn send_ws_mux(
    ws: &mut qioqio_daemon::RelayWsClient,
    msg: &RemoteMuxClientMsg,
) -> RemoteMuxServerMsg {
    ws.send(Message::Text(serde_json::to_string(msg).unwrap().into()))
        .await
        .unwrap();
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(t) => return serde_json::from_str(t.as_str()).unwrap(),
            Message::Ping(p) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            other => panic!("unexpected ws frame: {other:?}"),
        }
    }
}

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
