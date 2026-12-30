use std::sync::Arc;

use qioqio_core::{AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer};
use qioqio_daemon::local_session::{LocalSessionStatus, LocalWorkMode};
use qioqio_daemon::{RemoteDesktopSessionInfo, RemotePath};

use super::normalize_remote_file_path;
use crate::domain::ModuleScope;
use crate::infra::logging::TracingRingBuffer;
use crate::state::app_state::blackboard::BlackboardActivation;
use crate::state::{BlackboardEntrySummary, CompactionSupport, DesktopStore};

fn test_store() -> DesktopStore {
    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("desktop.toml");
    let db_path = dir.path().join("desktop.db");
    DesktopStore::bootstrap(rt, cfg_path, db_path, true, TracingRingBuffer::new())
}

#[test]
fn normalize_remote_file_path_handles_relative_abs_and_rejects_traversal() {
    assert_eq!(
        normalize_remote_file_path("recon/subdomains.txt", "/work"),
        Some((
            "recon/subdomains.txt".to_owned(),
            "/work/recon/subdomains.txt".to_owned()
        ))
    );
    assert_eq!(
        normalize_remote_file_path("/work/src/main.rs", "/work"),
        Some(("src/main.rs".to_owned(), "/work/src/main.rs".to_owned()))
    );
    assert_eq!(
        normalize_remote_file_path("/tmp/out.log", "/work"),
        Some(("/tmp/out.log".to_owned(), "/tmp/out.log".to_owned()))
    );
    assert_eq!(normalize_remote_file_path("../etc/passwd", "/work"), None);
    assert_eq!(
        normalize_remote_file_path("https://example.com/a", "/work"),
        None
    );
}

#[test]
fn modules_baseline_prefers_live_runtime_modules_for_container_cyber() {
    let mut store = test_store();
    let tid = store.add_remote_project("qioqio-cyber".to_owned(), "/work".to_owned());
    store.set_thread_scenario(&tid, "cyber");
    store.local_session_status.insert(
        tid.clone(),
        LocalSessionStatus {
            scenario: "cyber".to_owned(),
            scenario_locked_by_user: false,
            work_mode: LocalWorkMode::Auto,
            enabled_modules: vec![
                "m01_exact_search".to_owned(),
                "m02_progressive_skills".to_owned(),
                "m15_fact_cloud".to_owned(),
                "m17_radix_control".to_owned(),
            ],
            context_used_tokens: 0,
            context_window_tokens: 0,
            context_breakdown: Vec::new(),
            prefix_guard_epochs: Vec::new(),
            frontier_covered: 0,
            frontier_total: 0,
            facts_count: 0,
            findings_count: 0,
        },
    );
    let modules = store.resolve_modules_for_context(ModuleScope::Session, None, Some(&tid));
    let is_on = |id: &str| modules.iter().any(|m| m.spec.id == id && m.effective);
    assert!(is_on("m17_radix_control"), "live M17 must be enabled");
    assert!(
        !is_on("m14_frontier_ledger"),
        "static cyber default M14 must not override live cyber-radix modules"
    );
    assert_eq!(
        store.active_blackboard_activation(),
        BlackboardActivation::Standby
    );
}

#[test]
fn remote_ssh_blackboard_and_fact_cloud_never_read_local_disk() {
    let mut store = test_store();
    let tid = store.add_remote_project("qioqio-cyber".to_owned(), "/work".to_owned());

    // Hydrating from live LocalBlackboard fallback works without touching local disk.
    store.local_blackboard.insert(
        tid.clone(),
        vec![BlackboardEntrySummary {
            key: "finding/ssrf".to_owned(),
            owner: "worker".to_owned(),
            status: "core".to_owned(),
            kind: Some(BlackboardEntryKind::Finding),
            preview: "confirmed internal metadata hit".to_owned(),
        }],
    );
    let snap_fallback = store.active_blackboard_snapshot();
    assert_eq!(snap_fallback.entries.len(), 1);
    assert_eq!(snap_fallback.entries[0].key, "finding/ssrf");
    assert_eq!(
        store.active_blackboard_activation(),
        BlackboardActivation::StoreActive
    );

    // Full cached remote snapshot supersedes fallback.
    let full = crate::state::blackboard::build_blackboard_snapshot_from_entries(
        &store.runtime,
        crate::state::blackboard::BlackboardBackendKind::JsonlGit,
        Some(std::path::PathBuf::from(
            "/data/qioqio/desktop-remote/sessions/th-1/blackboard.jsonl",
        )),
        vec![BlackboardEntry::new(
            "recon/scope",
            BlackboardLayer::Working,
            BlackboardEntryKind::Fact,
            serde_json::json!({"domains": 152}),
            AgentId::from_string("worker"),
        )],
        Vec::new(),
    );
    store.remote_blackboard_snapshots.insert(tid.clone(), full);
    let snap_remote = store.active_blackboard_snapshot();
    assert_eq!(snap_remote.entries.len(), 1);
    assert_eq!(snap_remote.entries[0].key, "recon/scope");

    // Switching from a local thread with local Fact Cloud loaded to a Remote-SSH thread
    // must immediately clear stale local facts and tag `remote_host` without reading local DB.
    store.fact_cloud.remote_host = None;
    store.fact_cloud.store_initialized = true;
    store.refresh_fact_cloud_snapshot();
    assert_eq!(store.fact_cloud.remote_host.as_deref(), Some("qioqio-cyber"));
    assert!(!store.fact_cloud.store_initialized);
    assert!(store.fact_cloud.snapshot.is_none());

    // Remote compaction capability does not require local events.jsonl.
    store.config.use_in_memory_db = false;
    store.remote_session_info.insert(
        tid.clone(),
        RemoteDesktopSessionInfo {
            session_dir: RemotePath::from("/data/qioqio/desktop-remote/sessions/th-1"),
            facts_dir: RemotePath::from("/data/qioqio/facts"),
            blackboard_path: None,
            has_events: true,
            has_llm_trace: true,
            has_facts_db: false,
        },
    );
    let cap = store.compaction_capability_for_thread(&tid);
    assert_eq!(cap.support, CompactionSupport::Supported);
    assert!(
        cap.can_run_now,
        "remote thread with events must be compactable: {:?}",
        cap.blocked_reason
    );
}

#[test]
fn hydrate_projects_skips_remote_project_local_path_collision() {
    let dir = tempfile::tempdir().unwrap();
    let qio = dir.path().join(".qioqio");
    std::fs::create_dir_all(&qio).unwrap();
    std::fs::write(
        qio.join("profile.toml"),
        "[scenario]\nid = \"code-audit\"\n[plugins]\ndisabled = [\"m05_context_hygiene\"]\n",
    )
    .unwrap();

    let mut store = test_store();
    let _tid = store.add_remote_project(
        "qioqio-cyber".to_owned(),
        dir.path().display().to_string(),
    );
    store.hydrate_projects_from_profile_toml();
    let remote_proj = store
        .projects
        .iter()
        .find(|p| p.remote_host_id.as_deref() == Some("qioqio-cyber"))
        .unwrap();
    assert!(
        remote_proj.module_overrides.is_empty(),
        "remote project must never read local disk .qioqio/profile.toml"
    );
    assert!(
        !store.project_default_scenarios.contains_key(&remote_proj.id),
        "remote project must not inherit local directory default scenario"
    );
}
