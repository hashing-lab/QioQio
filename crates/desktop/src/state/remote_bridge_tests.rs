use super::*;
use crate::domain::{ApprovalTier, CANONICAL_DESKTOP_SCENARIOS, TimelineItem};
use crate::infra::http_client::GatewayProviderSummary;
use crate::infra::logging::TracingRingBuffer;
use crate::infra::service::{AcpBackendStatus, AgentBackend};
use crate::state::app_state::resolve_agent_backend_input;
use qioqio_daemon::RemoteSearchKind;

fn make_test_runtime() -> Arc<tokio::runtime::Runtime> {
    Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime"),
    )
}

fn make_test_store(rt: Arc<tokio::runtime::Runtime>, tmp: &tempfile::TempDir) -> DesktopStore {
    DesktopStore::bootstrap(
        rt,
        tmp.path().join("desktop.toml"),
        tmp.path().join("desktop.db"),
        true,
        TracingRingBuffer::new(),
    )
}

#[test]
fn sync_from_store_projects_threads_approvals_scenario_and_deltas() {
    let rt = make_test_runtime();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut store = make_test_store(Arc::clone(&rt), &tmp);
    let tid = store.create_thread(None, Some("Mobile Handoff Test".to_owned()));
    store.set_thread_scenario(&tid, "pentest-ctf");

    let (bridge, _rx) = DesktopRemoteBridge::new();
    let mut ev_rx = bridge.subscribe_events();
    bridge.sync_from_store(&store);

    let threads = rt.block_on(bridge.list_threads());
    let summary = threads
        .iter()
        .find(|t| t.id == tid && t.title == "Mobile Handoff Test")
        .expect("thread summary projected");
    assert_eq!(summary.scenario, "cyber");

    let snap1 = rt
        .block_on(bridge.get_thread_snapshot(&tid))
        .expect("snapshot exists");
    assert_eq!(snap1.thread.pending_approval_count, 0);
    assert_eq!(snap1.thread.scenario, "cyber");

    while ev_rx.try_recv().is_ok() {}

    bridge.sync_from_store(&store);
    assert!(ev_rx.try_recv().is_err(), "no event expected on unchanged store");

    store.timelines.entry(tid.clone()).or_default().push(
        TimelineItem::ApprovalCard {
            id: "card-1".to_owned(),
            tier: ApprovalTier::HighRisk,
            tool_name: "bash_pty".to_owned(),
            target: "git push --force".to_owned(),
            preview: String::new(),
            reason: "Force push".to_owned(),
            resolution: None,
        },
    );
    bridge.sync_from_store(&store);

    let snap2 = rt.block_on(bridge.get_thread_snapshot(&tid)).unwrap();
    assert_eq!(snap2.thread.pending_approval_count, 1);
    assert!(snap2.thread.revision > snap1.thread.revision);
    let ev = ev_rx.try_recv().expect("expected ThreadUpdated event");
    assert!(matches!(
        ev,
        RemoteBridgeEvent::ThreadUpdated {
            ref thread_id,
            has_pending_approval: true,
            ..
        } if thread_id == &tid
    ));
}

#[test]
fn list_workspaces_and_browse_host_dir_enforce_allowed_roots() {
    let rt = make_test_runtime();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("allowed_root");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(root.join("alpha/.git")).unwrap();
    std::fs::create_dir_all(root.join(".ssh")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let mut store = make_test_store(Arc::clone(&rt), &tmp);
    let (bridge, _rx) = DesktopRemoteBridge::new();
    bridge.sync_from_store(&store);

    let (_, empty_roots) = rt.block_on(bridge.list_workspaces());
    assert!(empty_roots.is_empty());
    assert!(rt.block_on(bridge.browse_host_dir(None)).is_err());

    store.config.remote_hub.allowed_browse_roots = vec![root.to_string_lossy().into_owned()];
    bridge.sync_from_store(&store);

    let (_, roots) = rt.block_on(bridge.list_workspaces());
    assert_eq!(roots.len(), 1);
    let listing = rt.block_on(bridge.browse_host_dir(None)).unwrap();
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].name, "alpha");
    assert!(listing.entries[0].is_git_repo);

    let err = rt
        .block_on(bridge.browse_host_dir(Some(outside.to_string_lossy().into_owned())))
        .unwrap_err();
    assert!(matches!(err, DaemonError::Unauthorized(_)));
}

#[test]
fn search_workspace_entries_uses_cached_thread_workdir() {
    let rt = make_test_runtime();
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/app.rs"), "fn main() {}").unwrap();
    std::fs::write(repo.join(".env"), "SECRET=1").unwrap();

    let mut store = make_test_store(Arc::clone(&rt), &tmp);
    store.add_project_from_path(&repo);
    let tid = store.active_thread_id.clone().expect("thread created");

    let (bridge, _rx) = DesktopRemoteBridge::new();
    bridge.sync_from_store(&store);

    let entries = rt
        .block_on(bridge.search_workspace_entries(&tid, "app", RemoteSearchKind::File, 20))
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "src/app.rs");

    let hidden = rt
        .block_on(bridge.search_workspace_entries(&tid, ".env", RemoteSearchKind::File, 20))
        .unwrap();
    assert!(hidden.is_empty());
}

#[test]
fn host_catalog_includes_canonical_scenarios_and_filters_forbidden_ids() {
    let rt = make_test_runtime();
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut store = make_test_store(Arc::clone(&rt), &tmp);
    store.local_acp_backends = vec![AcpBackendStatus {
        backend: AgentBackend::AcpClaudeCode,
        installed: true,
        via_npx_fallback: false,
        binary_path: None,
    }];
    store.live_providers = vec![
        GatewayProviderSummary {
            id: "openai".to_owned(),
            name: "OpenAI".to_owned(),
            protocol: "openai".to_owned(),
            base_url: "https://api.openai.com/v1".to_owned(),
            enabled: true,
            key_stored: true,
            local: Some(false),
            health: "ok".to_owned(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some(vec!["gpt-5".to_owned(), "antigravity-proxy".to_owned()]),
            auth_type: None,
        },
        GatewayProviderSummary {
            id: "antigravity-relay".to_owned(),
            name: "Antigravity".to_owned(),
            protocol: "openai".to_owned(),
            base_url: "http://127.0.0.1:9999".to_owned(),
            enabled: true,
            key_stored: true,
            local: Some(false),
            health: "ok".to_owned(),
            p50: None,
            err_rate: None,
            last_error: None,
            discovered_models: Some(vec!["leaked-model".to_owned()]),
            auth_type: None,
        },
    ];

    let (bridge, _rx) = DesktopRemoteBridge::new();
    bridge.sync_from_store(&store);
    let catalog = rt.block_on(bridge.get_host_catalog());

    assert_eq!(catalog.default_scenario, "minimal");
    assert_eq!(catalog.work_modes, vec!["act", "plan", "auto"]);
    assert_eq!(catalog.scenarios.len(), CANONICAL_DESKTOP_SCENARIOS.len());
    assert!(catalog.agents.iter().any(|a| a.id == "native" && a.available));
    assert!(catalog.agents.iter().any(|a| a.id == "claude_code" && a.available));
    assert!(catalog.models.iter().any(|m| m.id == "gpt-5"));
    assert!(!catalog.models.iter().any(|m| m.id.contains("antigravity") || m.id == "leaked-model"));
}

#[test]
fn agent_backend_resolution_accepts_slugs_and_display_names() {
    assert_eq!(resolve_agent_backend_input("native"), Some(AgentBackend::Native));
    assert_eq!(resolve_agent_backend_input("QioQio"), Some(AgentBackend::Native));
    assert_eq!(
        resolve_agent_backend_input("claude_code"),
        Some(AgentBackend::AcpClaudeCode)
    );
    assert_eq!(
        resolve_agent_backend_input("Claude Code"),
        Some(AgentBackend::AcpClaudeCode)
    );
    assert_eq!(resolve_agent_backend_input("codex"), Some(AgentBackend::AcpCodex));
    assert_eq!(resolve_agent_backend_input("CODEX"), Some(AgentBackend::AcpCodex));
    assert_eq!(
        resolve_agent_backend_input("antigravity"),
        Some(AgentBackend::AcpAntigravity)
    );
    assert_eq!(resolve_agent_backend_input("zcode"), Some(AgentBackend::AcpZcode));
    assert_eq!(resolve_agent_backend_input("pi_agent"), Some(AgentBackend::AcpPi));
    assert_eq!(resolve_agent_backend_input("Pi"), Some(AgentBackend::AcpPi));
    assert_eq!(resolve_agent_backend_input("nonexistent"), None);
}

#[test]
fn bridge_dispatches_set_thread_config_resolve_plan_and_rewind_commands() {
    let rt = make_test_runtime();
    let (bridge, mut rx) = DesktopRemoteBridge::new();

    let h1 = rt.spawn({
        let bridge = Arc::clone(&bridge);
        async move {
            bridge
                .set_thread_config(
                    "th-1",
                    Some("code-audit".to_owned()),
                    Some("plan".to_owned()),
                    Some("gpt-5".to_owned()),
                    Some("codex".to_owned()),
                )
                .await
        }
    });
    match rt.block_on(rx.recv()).expect("cmd 1") {
        DesktopRemoteCommand::SetThreadConfig {
            thread_id,
            scenario,
            work_mode,
            model_id,
            agent_backend,
            reply,
        } => {
            assert_eq!(thread_id, "th-1");
            assert_eq!(scenario.as_deref(), Some("code-audit"));
            assert_eq!(work_mode.as_deref(), Some("plan"));
            assert_eq!(model_id.as_deref(), Some("gpt-5"));
            assert_eq!(agent_backend.as_deref(), Some("codex"));
            let _ = reply.send(Err(DaemonError::InvalidTarget("ok".to_owned())));
        }
        _ => panic!("unexpected command variant"),
    }
    assert!(rt.block_on(h1).unwrap().is_err());

    let h2 = rt.spawn({
        let bridge = Arc::clone(&bridge);
        async move { bridge.resolve_plan("th-1", "plan-1", true).await }
    });
    match rt.block_on(rx.recv()).expect("cmd 2") {
        DesktopRemoteCommand::ResolvePlan {
            thread_id,
            card_id,
            approve,
            reply,
        } => {
            assert_eq!(thread_id, "th-1");
            assert_eq!(card_id, "plan-1");
            assert!(approve);
            let _ = reply.send(Ok(()));
        }
        _ => panic!("unexpected command variant"),
    }
    assert!(rt.block_on(h2).unwrap().is_ok());

    let h3 = rt.spawn({
        let bridge = Arc::clone(&bridge);
        async move { bridge.rewind_thread("th-1", "msg-1", true).await }
    });
    match rt.block_on(rx.recv()).expect("cmd 3") {
        DesktopRemoteCommand::RewindThread {
            thread_id,
            target_message_id,
            revert_files,
            reply,
        } => {
            assert_eq!(thread_id, "th-1");
            assert_eq!(target_message_id, "msg-1");
            assert!(revert_files);
            let _ = reply.send(Ok(()));
        }
        _ => panic!("unexpected command variant"),
    }
    assert!(rt.block_on(h3).unwrap().is_ok());
}
