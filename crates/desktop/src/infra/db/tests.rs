use rusqlite::{Connection, params};

use crate::domain::{PresetId, TimelineItem, WorkspaceStrategy, build_preset_snapshot};
use crate::infra::service::AgentBackend;

use super::DesktopDb;
use super::schema::MIGRATION_0001;

#[test]
fn sqlite_wal_file_migrations_and_roundtrip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("desktop_test.db");
    let db = DesktopDb::open_file(&db_path).expect("open file db");

    let snap = build_preset_snapshot(PresetId::MultiFileDiffAndCheckpoints);
    db.seed_snapshot(&snap).expect("seed snapshot");

    let stats = db.stats().expect("stats");
    assert_eq!(stats.journal_mode.to_lowercase(), "wal");
    assert_eq!(stats.projects, snap.projects.len());
    assert_eq!(stats.threads, snap.threads.len());
    assert!(stats.timeline_items > 0);
    assert!(stats.diff_files > 0);

    let loaded = db.load_workspace().expect("load").expect("non-empty");
    assert_eq!(loaded.projects.len(), snap.projects.len());
    assert_eq!(loaded.threads.len(), snap.threads.len());
    for (orig, got) in snap.threads.iter().zip(loaded.threads.iter()) {
        assert_eq!(got.agent_backend, orig.agent_backend);
    }

    let mut updated = loaded.threads[0].clone();
    updated.agent_backend = AgentBackend::AcpClaudeCode;
    db.upsert_thread(&updated).expect("upsert updated backend");
    let reloaded = db.load_workspace().expect("reload").expect("non-empty");
    assert_eq!(
        reloaded
            .threads
            .iter()
            .find(|t| t.id == updated.id)
            .expect("updated thread")
            .agent_backend,
        AgentBackend::AcpClaudeCode
    );

    let first_id = loaded.threads[0].id.clone();
    db.delete_thread(&first_id).expect("delete thread");
    let after_del = db.stats().expect("stats after delete");
    assert_eq!(after_del.threads, snap.threads.len() - 1);

    db.reset_all().expect("reset");
    let empty = db.load_workspace().expect("load empty");
    assert!(empty.is_none());
}

#[tokio::test]
async fn tokio_async_seed_all_presets() {
    let db = DesktopDb::open_in_memory().expect("in-memory db");
    for preset in PresetId::ALL {
        let snap = build_preset_snapshot(preset);
        db.seed_snapshot_async(snap.clone())
            .await
            .expect("async seed");
        let stats = db.stats().expect("stats");
        assert_eq!(stats.projects, snap.projects.len());
        assert_eq!(stats.threads, snap.threads.len());
    }
}

#[test]
fn v1_sqlite_database_upgrades_cleanly_to_v2_with_native_agent_backend() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v1.db");
    {
        let conn = Connection::open(&db_path).expect("open v1 db");
        conn.execute_batch(MIGRATION_0001).expect("seed v1 schema");
        conn.execute_batch("PRAGMA user_version = 1;")
            .expect("set v1 user_version");
        conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('p1', 'Proj', '/tmp/p', 'main', '', 0, 0)",
                [],
            )
            .expect("insert project");
        let strategy_json =
            serde_json::to_string(&WorkspaceStrategy::Local).expect("serialize strategy");
        conn.execute(
            "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order
                 ) VALUES ('t1', 'p1', 'Legacy v1 thread', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"medium\"',
                           0, 200000, 0, 0, '1d', 0, 0)",
            params![strategy_json],
        )
        .expect("insert v1 thread");
    }
    let db = DesktopDb::open_file(&db_path).expect("upgrade v1 -> v2");
    let loaded = db
        .load_workspace()
        .expect("load upgraded")
        .expect("non-empty");
    assert_eq!(loaded.threads.len(), 1);
    assert_eq!(loaded.threads[0].agent_backend, AgentBackend::Native);
}

#[test]
fn timeline_handoff_and_legacy_assistant_turn_roundtrip() {
    use crate::domain::HandoffStatus;

    let db = DesktopDb::open_in_memory().expect("in-memory db");
    let snap = build_preset_snapshot(PresetId::IdleWorkspace);
    db.seed_snapshot(&snap).expect("seed");
    let tid = snap.threads[0].id.clone();

    let items = vec![
        TimelineItem::SessionHandoff {
            id: "handoff-1".into(),
            from_backend: AgentBackend::AcpClaudeCode,
            to_backend: AgentBackend::AcpCodex,
            source_thread_id: "src-1".into(),
            source_title: "Rate limiter review".into(),
            message_count: 2,
            turn_count: 1,
            payload: "Internal compressed context".into(),
            status: HandoffStatus::Delivered,
            timestamp: "10:30".into(),
            expanded: false,
        },
        TimelineItem::AssistantTurn {
            id: "turn-codex-1".into(),
            model_id: "gpt-5.3-codex".into(),
            agent_backend: Some(AgentBackend::AcpCodex),
            participant: None,
            task_worktree_id: None,
            thinking: None,
            work_log: vec![],
            work_log_collapsed: false,
            markdown: "Done".into(),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 420,
            tokens_in: 12,
            tokens_out: 6,
            cached_tokens: 0,
            cost_usd: 0.0,
        },
    ];
    db.replace_thread_timeline(&tid, &items)
        .expect("replace timeline");

    // Legacy AssistantTurn without `agent_backend` field deserializes cleanly with `None`.
    let legacy_json = r#"{"kind":"assistant_turn","id":"turn-old","model_id":"claude-sonnet-4-5","thinking":null,"work_log":[],"work_log_collapsed":false,"markdown":"legacy","is_streaming":false,"duration_ms":10,"tokens_in":1,"tokens_out":1,"cached_tokens":0,"cost_usd":0.0}"#;
    let legacy_item: TimelineItem =
        serde_json::from_str(legacy_json).expect("legacy assistant turn parses");
    assert!(matches!(
        legacy_item,
        TimelineItem::AssistantTurn {
            agent_backend: None,
            ..
        }
    ));

    let loaded = db.load_workspace().expect("load").expect("non-empty");
    let reloaded = loaded.timelines.get(&tid).expect("reloaded timeline");
    assert_eq!(reloaded.len(), 2);
    assert!(matches!(
        &reloaded[0],
        TimelineItem::SessionHandoff {
            from_backend: AgentBackend::AcpClaudeCode,
            to_backend: AgentBackend::AcpCodex,
            status: HandoffStatus::Delivered,
            expanded: false,
            ..
        }
    ));
    assert!(matches!(
        &reloaded[1],
        TimelineItem::AssistantTurn {
            agent_backend: Some(AgentBackend::AcpCodex),
            ..
        }
    ));
}

#[test]
fn v3_sqlite_migration_clears_unverified_placeholders_while_preserving_timeline_bytes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v3.db");
    let raw_payload = serde_json::to_string(&TimelineItem::UserMessage {
        id: "u-legacy-1".into(),
        text: "Legacy v3 user prompt must remain untouched".into(),
        chips: Vec::new(),
        timestamp: "09:15".into(),
        target_member_handles: Vec::new(),
    })
    .expect("serialize payload");
    {
        let conn = Connection::open(&db_path).expect("open v3 db");
        conn.execute_batch(MIGRATION_0001).expect("seed v1");
        conn.execute_batch(
            "ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';
                 ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 3;",
        )
        .expect("upgrade to v3");
        conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('p-v3', 'LegacyProj', '/tmp/legacy', 'main', '', 0, 0)",
                [],
            )
            .expect("insert project");
        let strategy_json =
            serde_json::to_string(&WorkspaceStrategy::Local).expect("serialize strategy");
        conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms
                 ) VALUES ('t-v3', 'p-v3', 'Legacy v3 thread', 0, '\"idle\"', '\"act\"',
                           ?1, 'custom/local-unknown-model', '\"medium\"',
                           4200, 200000, 0, 0, '2d', 0, 0, '\"Native\"', 1000, 0)",
                params![strategy_json],
            )
            .expect("insert v3 thread with placeholder 4200/200000");
        conn.execute(
            "INSERT INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES ('t-v3::u-legacy-1', 't-v3', 0, ?1)",
            params![raw_payload],
        )
        .expect("insert v3 timeline row");
    }

    let db = DesktopDb::open_file(&db_path).expect("migrate v3 -> v5");
    let loaded = db.load_workspace().expect("load").expect("non-empty");
    let th = loaded
        .threads
        .iter()
        .find(|t| t.id == "t-v3")
        .expect("migrated thread");
    assert_eq!(
        th.context_used_tokens, 0,
        "placeholder 4200 must be cleared"
    );
    assert_eq!(
        th.context_limit_tokens, 0,
        "placeholder 200000 must be cleared"
    );
    assert_eq!(th.last_input_tokens, None);
    assert_eq!(th.last_turn_input_tokens, None);
    assert_eq!(th.active_context_tokens_est, None);
    let usage = th.context_usage_view();
    assert_eq!(usage.source, crate::domain::ContextUsageSource::Unknown);
    assert_eq!(usage.limit_tokens, None);
    assert_eq!(usage.percent, None);

    // Verify original timeline_items payload JSON is preserved byte-for-byte
    let conn = Connection::open(&db_path).expect("reopen raw conn");
    let stored_payload: String = conn
        .query_row(
            "SELECT payload_json FROM timeline_items WHERE id = 't-v3::u-legacy-1'",
            [],
            |row| row.get(0),
        )
        .expect("select raw payload");
    assert_eq!(stored_payload, raw_payload);
}

#[test]
fn v4_sqlite_migration_clears_stale_200k_on_unlisted_model_even_with_partial_telemetry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v4.db");
    let raw_payload = serde_json::to_string(&TimelineItem::UserMessage {
        id: "u-v4-1".into(),
        text: "Legacy v4 user message must survive untouched".into(),
        chips: Vec::new(),
        timestamp: "10:42".into(),
        target_member_handles: Vec::new(),
    })
    .expect("serialize payload");
    {
        let conn = Connection::open(&db_path).expect("open v4 db");
        conn.execute_batch(MIGRATION_0001).expect("seed v1");
        conn.execute_batch(
            "ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';
                 ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN last_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN last_turn_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN active_context_tokens_est INTEGER;
                 PRAGMA user_version = 4;",
        )
        .expect("upgrade to v4");
        conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('p-v4', 'LegacyV4Proj', '/tmp/legacy-v4', 'main', '', 0, 0)",
                [],
            )
            .expect("insert project");
        let strategy_json =
            serde_json::to_string(&WorkspaceStrategy::Local).expect("serialize strategy");

        // Thread A: unlisted model with partial real telemetry (`last_input_tokens = 321`) + stale placeholder 200_000
        conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                    last_input_tokens, last_turn_input_tokens, active_context_tokens_est
                 ) VALUES ('t-v4-unlisted', 'p-v4', 'Unlisted v4', 0, '\"idle\"', '\"act\"',
                           ?1, 'custom/unlisted-v4', '\"medium\"',
                           321, 200000, 0, 0, '1h', 0, 0, '\"Native\"', 2000, 0,
                           321, NULL, NULL)",
                params![strategy_json],
            )
            .expect("insert unlisted v4 thread");

        // Thread B: known catalog model whose verified context window IS 200_000 -> MUST be preserved
        conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                    last_input_tokens, last_turn_input_tokens, active_context_tokens_est
                 ) VALUES ('t-v4-claude', 'p-v4', 'Catalog Claude', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"medium\"',
                           500, 200000, 0, 0, '1h', 0, 1, '\"Native\"', 2001, 0,
                           500, 500, 620)",
                params![strategy_json],
            )
            .expect("insert catalog v4 thread");

        // Thread C: unlisted model with a non-placeholder runtime-reported window (65_536) -> MUST be preserved
        conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                    last_input_tokens, last_turn_input_tokens, active_context_tokens_est
                 ) VALUES ('t-v4-custom-win', 'p-v4', 'Reported 64k', 0, '\"idle\"', '\"act\"',
                           ?1, 'custom/reported-64k', '\"medium\"',
                           410, 65536, 0, 0, '1h', 0, 2, '\"Native\"', 2002, 0,
                           410, 410, 480)",
                params![strategy_json],
            )
            .expect("insert reported-window v4 thread");

        conn.execute(
            "INSERT INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES ('t-v4-unlisted::u-v4-1', 't-v4-unlisted', 0, ?1)",
            params![raw_payload],
        )
        .expect("insert v4 timeline row");
    }

    let db = DesktopDb::open_file(&db_path).expect("migrate v4 -> v6");
    let loaded = db.load_workspace().expect("load").expect("non-empty");

    let th_unlisted = loaded
        .threads
        .iter()
        .find(|t| t.id == "t-v4-unlisted")
        .expect("unlisted thread");
    assert_eq!(
        th_unlisted.context_limit_tokens, 0,
        "unlisted v4 thread must clear unverified 200_000 placeholder even with partial telemetry"
    );
    assert_eq!(
        th_unlisted.last_input_tokens,
        Some(321),
        "real last_input_tokens telemetry must be preserved"
    );
    let usage_unlisted = th_unlisted.context_usage_view();
    assert_eq!(usage_unlisted.limit_tokens, None);
    assert_eq!(usage_unlisted.percent, None);

    let th_claude = loaded
        .threads
        .iter()
        .find(|t| t.id == "t-v4-claude")
        .expect("claude thread");
    assert_eq!(
        th_claude.context_limit_tokens, 200_000,
        "verified catalog 200_000 window must be preserved"
    );
    assert_eq!(th_claude.last_input_tokens, Some(500));
    assert_eq!(th_claude.active_context_tokens_est, Some(620));

    let th_custom = loaded
        .threads
        .iter()
        .find(|t| t.id == "t-v4-custom-win")
        .expect("custom-win thread");
    assert_eq!(
        th_custom.context_limit_tokens, 65_536,
        "non-placeholder runtime-reported window must be preserved"
    );

    let conn = Connection::open(&db_path).expect("reopen raw conn");
    let stored_payload: String = conn
        .query_row(
            "SELECT payload_json FROM timeline_items WHERE id = 't-v4-unlisted::u-v4-1'",
            [],
            |row| row.get(0),
        )
        .expect("select raw payload");
    assert_eq!(stored_payload, raw_payload);
}

#[test]
fn v6_migration_updates_legacy_seed_branding_while_preserving_custom_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v6.db");
    let custom_strategy = serde_json::to_string(&WorkspaceStrategy::Worktree {
        branch: "custom/my-branch".into(),
        path: ".worktrees/my-branch".into(),
    })
    .expect("custom strategy");
    let legacy_strategy = serde_json::to_string(&WorkspaceStrategy::Worktree {
        branch: "t3code/gpui-desktop".into(),
        path: ".worktrees/gpui-desktop".into(),
    })
    .expect("legacy strategy");
    let legacy_cp = serde_json::to_string(&TimelineItem::CheckpointMarker {
        id: "cp-legacy".into(),
        turn_index: 2,
        git_ref: "refs/t3/checkpoints/turn-2".into(),
        files_changed: 1,
        added: 5,
        removed: 2,
        summary: "legacy checkpoint".into(),
    })
    .expect("cp payload");
    let custom_msg = serde_json::to_string(&TimelineItem::UserMessage {
        id: "u-custom".into(),
        text: "Keep my custom branch & note intact".into(),
        chips: Vec::new(),
        timestamp: "09:01".into(),
        target_member_handles: Vec::new(),
    })
    .expect("custom msg");

    {
        let conn = Connection::open(&db_path).expect("open v6 db");
        conn.execute_batch(MIGRATION_0001).expect("seed v1");
        conn.execute_batch(
            "ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';
                 ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN last_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN last_turn_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN active_context_tokens_est INTEGER;
                 ALTER TABLE threads ADD COLUMN pending_compaction_request_id TEXT;
                 PRAGMA user_version = 6;",
        )
        .expect("upgrade to v6");

        conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('proj-legacy', 't3-control-plane', '~/workspace/t3-control-plane', 'main', '', 0, 0)",
                [],
            )
            .expect("insert legacy project");
        conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('proj-custom', 'my-app', '~/workspace/my-app', 'main', '', 0, 1)",
                [],
            )
            .expect("insert custom project");

        conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms
                 ) VALUES ('th-legacy', 'proj-legacy', 'Build GPUI desktop crate matching T3 Code UI', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"high\"', 0, 200000, 0, 0, '1m', 0, 0, '\"Native\"', 1000, 0)",
                params![legacy_strategy],
            )
            .expect("insert legacy thread");
        conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms
                 ) VALUES ('th-custom', 'proj-custom', 'My custom thread', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"high\"', 0, 200000, 0, 0, '2m', 0, 1, '\"Native\"', 900, 0)",
                params![custom_strategy],
            )
            .expect("insert custom thread");

        conn.execute(
            "INSERT INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES ('th-legacy::cp-legacy', 'th-legacy', 0, ?1)",
            params![legacy_cp],
        )
        .expect("insert legacy cp");
        conn.execute(
            "INSERT INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES ('th-custom::u-custom', 'th-custom', 0, ?1)",
            params![custom_msg],
        )
        .expect("insert custom msg");
    }

    let db = DesktopDb::open_file(&db_path).expect("migrate v6 -> v7");
    let loaded = db.load_workspace().expect("load").expect("non-empty");

    let legacy_proj = loaded
        .projects
        .iter()
        .find(|p| p.id == "proj-legacy")
        .expect("legacy proj");
    assert_eq!(legacy_proj.name, "qioqio-control-plane");
    assert_eq!(legacy_proj.root_path, "~/workspace/qioqio-control-plane");

    let custom_proj = loaded
        .projects
        .iter()
        .find(|p| p.id == "proj-custom")
        .expect("custom proj");
    assert_eq!(custom_proj.name, "my-app");

    let legacy_th = loaded
        .threads
        .iter()
        .find(|t| t.id == "th-legacy")
        .expect("legacy thread");
    assert_eq!(legacy_th.title, "Build GPUI desktop workspace");
    assert_eq!(
        legacy_th.workspace_strategy,
        WorkspaceStrategy::Worktree {
            branch: "qioqio/gpui-desktop".into(),
            path: ".worktrees/gpui-desktop".into(),
        }
    );

    let custom_th = loaded
        .threads
        .iter()
        .find(|t| t.id == "th-custom")
        .expect("custom thread");
    assert_eq!(custom_th.title, "My custom thread");
    assert_eq!(
        custom_th.workspace_strategy,
        WorkspaceStrategy::Worktree {
            branch: "custom/my-branch".into(),
            path: ".worktrees/my-branch".into(),
        }
    );

    let cp_items = loaded.timelines.get("th-legacy").expect("legacy timeline");
    match &cp_items[0] {
        TimelineItem::CheckpointMarker { git_ref, .. } => {
            assert_eq!(git_ref, "refs/qioqio/checkpoints/turn-2");
        }
        other => panic!("unexpected timeline item: {other:?}"),
    }

    let custom_items = loaded.timelines.get("th-custom").expect("custom timeline");
    match &custom_items[0] {
        TimelineItem::UserMessage { text, .. } => {
            assert_eq!(text, "Keep my custom branch & note intact");
        }
        other => panic!("unexpected timeline item: {other:?}"),
    }
}

#[test]
fn v8_to_v9_migration_adds_archive_columns_and_roundtrips_archived_threads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v8.db");
    let strategy_json =
        serde_json::to_string(&WorkspaceStrategy::Local).expect("serialize strategy");
    {
        let conn = Connection::open(&db_path).expect("open v8 db");
        conn.execute_batch(MIGRATION_0001).expect("seed v1");
        conn.execute_batch(
            "ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';
                 ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN last_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN last_turn_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN active_context_tokens_est INTEGER;
                 ALTER TABLE threads ADD COLUMN pending_compaction_request_id TEXT;
                 ALTER TABLE threads ADD COLUMN created_at_ms INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 8;",
        )
        .expect("upgrade to v8");
        conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('p-v8', 'ArchiveProj', '/tmp/archive-proj', 'main', '', 0, 0)",
                [],
            )
            .expect("insert project");
        conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms,
                    pinned_at_ms, created_at_ms
                 ) VALUES ('t-v8', 'p-v8', 'Pre-archive thread', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"medium\"',
                           0, 200000, 0, 0, '5m', 0, 0, '\"Native\"', 1700000000000, 0, 1700000000000)",
                params![strategy_json],
            )
            .expect("insert v8 thread");
    }

    let db = DesktopDb::open_file(&db_path).expect("migrate v8 -> v9");
    let loaded = db.load_workspace().expect("load").expect("non-empty");
    let mut th = loaded
        .threads
        .into_iter()
        .find(|t| t.id == "t-v8")
        .expect("migrated thread");
    assert!(
        !th.archived,
        "migrated v8 threads must default to unarchived"
    );
    assert_eq!(th.archived_at_ms, 0);

    // Persist archived state and reload from disk to verify v9 round-trip.
    th.archived = true;
    th.archived_at_ms = 1_760_000_000_123;
    db.upsert_thread(&th).expect("persist archived state");
    drop(db);

    let reopened = DesktopDb::open_file(&db_path).expect("reopen v9 db");
    let reloaded = reopened
        .load_workspace()
        .expect("reload")
        .expect("non-empty");
    let persisted = reloaded
        .threads
        .iter()
        .find(|t| t.id == "t-v8")
        .expect("reloaded thread");
    assert!(persisted.archived);
    assert_eq!(persisted.archived_at_ms, 1_760_000_000_123);
}

#[test]
fn v12_remote_ssh_project_host_id_roundtrips_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("v12_remote.db");
    let db = DesktopDb::open_file(&db_path).expect("open v12 db");

    let proj = crate::domain::Project {
        id: "proj-ssh-gpu".into(),
        name: "llm-core".into(),
        root_path: "/workspace/llm-core".into(),
        default_branch: "main".into(),
        git_remote: "ssh://dev@gpu-box:2222".into(),
        collapsed: false,
        module_overrides: Default::default(),
        module_option_overrides: Default::default(),
        remote_host_id: Some("dev@gpu-box:2222".into()),
    };
    db.upsert_project(&proj).expect("upsert remote project");
    drop(db);

    let reopened = DesktopDb::open_file(&db_path).expect("reopen v12 db");
    let loaded = reopened
        .load_workspace()
        .expect("load")
        .expect("non-empty");
    let found = loaded
        .projects
        .iter()
        .find(|p| p.id == "proj-ssh-gpu")
        .expect("remote project persisted");
    assert!(found.is_remote());
    assert_eq!(found.remote_host_id.as_deref(), Some("dev@gpu-box:2222"));
    assert_eq!(found.root_path, "/workspace/llm-core");
}

#[test]
fn v13_thread_scenario_id_roundtrips_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("v13_scenario.db");
    let db = DesktopDb::open_file(&db_path).expect("open v13 db");

    let mut snap = crate::domain::build_preset_snapshot(crate::domain::PresetId::IdleWorkspace);
    snap.threads[0].scenario_id = Some("code-audit".into());
    db.seed_snapshot(&snap).expect("seed");
    drop(db);

    let reopened = DesktopDb::open_file(&db_path).expect("reopen v13 db");
    let loaded = reopened
        .load_workspace()
        .expect("load")
        .expect("non-empty");
    assert_eq!(loaded.threads[0].scenario_id.as_deref(), Some("code-audit"));

    let mut updated = loaded.threads[0].clone();
    updated.scenario_id = Some("cyber".into());
    reopened.upsert_thread(&updated).expect("upsert thread");
    drop(reopened);

    let reopened2 = DesktopDb::open_file(&db_path).expect("reopen2");
    let loaded2 = reopened2
        .load_workspace()
        .expect("load2")
        .expect("non-empty");
    assert_eq!(loaded2.threads[0].scenario_id.as_deref(), Some("cyber"));
}

#[test]
fn v17_to_v18_migration_adds_room_config_and_roundtrips_multi_agent_threads() {
    use crate::domain::{
        ApprovalTier, ParticipantTag, ReasoningEffort, RoomConfig, RoomParticipant,
        RoomTaskWorktree,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v17.db");
    let strategy_json =
        serde_json::to_string(&WorkspaceStrategy::Local).expect("serialize strategy");

    {
        let conn = Connection::open(&db_path).expect("open v17 db");
        conn.execute_batch(MIGRATION_0001).expect("seed v1");
        conn.execute_batch(
            "ALTER TABLE projects ADD COLUMN module_overrides_json TEXT NOT NULL DEFAULT '{}';
             ALTER TABLE projects ADD COLUMN module_option_overrides_json TEXT NOT NULL DEFAULT '{}';
             ALTER TABLE projects ADD COLUMN remote_host_id TEXT;
             ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';
             ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE threads ADD COLUMN created_at_ms INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE threads ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE threads ADD COLUMN archived_at_ms INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE threads ADD COLUMN last_input_tokens INTEGER;
             ALTER TABLE threads ADD COLUMN last_turn_input_tokens INTEGER;
             ALTER TABLE threads ADD COLUMN active_context_tokens_est INTEGER;
             ALTER TABLE threads ADD COLUMN pending_compaction_request_id TEXT;
             ALTER TABLE threads ADD COLUMN module_overrides_json TEXT NOT NULL DEFAULT '{}';
             ALTER TABLE threads ADD COLUMN module_option_overrides_json TEXT NOT NULL DEFAULT '{}';
             ALTER TABLE threads ADD COLUMN scenario_id TEXT;
             PRAGMA user_version = 17;",
        )
        .expect("upgrade to v17");
        conn.execute(
            "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
             VALUES ('p-v17', 'LegacyProj', '/tmp/legacy-v17', 'main', '', 0, 0)",
            [],
        )
        .expect("insert project");
        conn.execute(
            "INSERT INTO threads (
                id, project_id, title, pinned, status_json, work_mode_json,
                workspace_strategy_json, model_id, reasoning_effort_json,
                context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                updated_at, unread, sort_order, agent_backend_json, last_activity_ms,
                pinned_at_ms, created_at_ms
             ) VALUES ('t-v17-single', 'p-v17', 'Legacy single-agent thread', 0, '\"idle\"', '\"act\"',
                       ?1, 'claude-sonnet-4-5', '\"high\"',
                       0, 200000, 0, 0, '3m', 0, 0, '\"Native\"', 1700000000000, 0, 1700000000000)",
            params![strategy_json],
        )
        .expect("insert legacy v17 thread");
    }

    let db = DesktopDb::open_file(&db_path).expect("migrate v17 -> v18");
    let loaded = db.load_workspace().expect("load").expect("non-empty");
    let mut th = loaded
        .threads
        .into_iter()
        .find(|t| t.id == "t-v17-single")
        .expect("legacy thread");
    assert_eq!(th.room_config, None);
    assert!(!th.is_multi_agent_room());

    let room_cfg = RoomConfig {
        participants: vec![
            RoomParticipant {
                id: "m-lead".into(),
                handle: "lead".into(),
                display_name: "Lead".into(),
                backend: AgentBackend::Native,
                model_id: Some("claude-sonnet-4-5".into()),
                reasoning_effort: Some(ReasoningEffort::High),
                role_prompt: Some("Coordinate work".into()),
                read_only: false,
                is_lead: true,
            },
            RoomParticipant {
                id: "m-codex".into(),
                handle: "codex".into(),
                display_name: "Codex".into(),
                backend: AgentBackend::AcpCodex,
                model_id: None,
                reasoning_effort: None,
                role_prompt: None,
                read_only: false,
                is_lead: false,
            },
        ],
        default_target_member_id: Some("m-lead".into()),
        task_worktrees: vec![RoomTaskWorktree {
            task_id: "task-1".into(),
            branch: "room/task-1".into(),
            path: "/tmp/wt/task-1".into(),
            member_id: Some("m-codex".into()),
            member_handle: Some("codex".into()),
            summary: "Fix auth".into(),
        }],
    };
    th.room_config = Some(room_cfg.clone());
    let tag = room_cfg.participant_tag("m-codex").expect("tag");
    let timeline = vec![
        TimelineItem::UserMessage {
            id: "u-room-1".into(),
            text: "@codex fix auth".into(),
            chips: Vec::new(),
            timestamp: "2026-12-21T09:30:00Z".into(),
            target_member_handles: vec!["codex".into()],
        },
        TimelineItem::AssistantTurn {
            id: "turn-room-1".into(),
            model_id: "gpt-5.3-codex".into(),
            agent_backend: Some(AgentBackend::AcpCodex),
            participant: Some(tag.clone()),
            task_worktree_id: Some("task-1".into()),
            thinking: None,
            work_log: Vec::new(),
            work_log_collapsed: false,
            markdown: "Patched token refresh".into(),
            segments: Vec::new(),
            is_streaming: false,
            duration_ms: 510,
            tokens_in: 120,
            tokens_out: 45,
            cached_tokens: 0,
            cost_usd: 0.0,
        },
        TimelineItem::ApprovalCard {
            id: "appr-room-1".into(),
            tier: ApprovalTier::Standard,
            tool_name: "bash".into(),
            target: "cargo test".into(),
            preview: String::new(),
            reason: "Run tests".into(),
            resolution: None,
            participant: Some(ParticipantTag {
                member_id: "m-codex".into(),
                handle: "codex".into(),
                display_name: "Codex".into(),
                accent_slot: 1,
            }),
        },
    ];
    db.commit_thread_and_timeline(&th, &timeline)
        .expect("commit multi-agent thread + timeline");
    drop(db);

    let reopened = DesktopDb::open_file(&db_path).expect("reopen v18 db");
    let reloaded = reopened
        .load_workspace()
        .expect("reload")
        .expect("non-empty");
    let persisted = reloaded
        .threads
        .iter()
        .find(|t| t.id == "t-v17-single")
        .expect("reloaded thread");
    assert!(persisted.is_multi_agent_room());
    assert_eq!(persisted.room_config.as_ref(), Some(&room_cfg));

    let reloaded_tl = reloaded
        .timelines
        .get("t-v17-single")
        .expect("reloaded timeline");
    assert_eq!(reloaded_tl.len(), 3);
    assert!(matches!(
        &reloaded_tl[0],
        TimelineItem::UserMessage { target_member_handles, .. }
            if target_member_handles == &vec!["codex".to_owned()]
    ));
    assert!(matches!(
        &reloaded_tl[1],
        TimelineItem::AssistantTurn {
            participant: Some(p),
            task_worktree_id: Some(wt_id),
            ..
        } if p.member_id == "m-codex" && p.accent_slot == 1 && wt_id == "task-1"
    ));
    assert!(matches!(
        &reloaded_tl[2],
        TimelineItem::ApprovalCard {
            participant: Some(p),
            ..
        } if p.member_id == "m-codex"
    ));
}

#[test]
fn incremental_timeline_sync_updates_dirty_rows_appends_and_falls_back_on_truncation() {
    use crate::domain::{SessionStatus, ThinkingBlock};

    let db = DesktopDb::open_in_memory().expect("in-memory db");
    let snap = build_preset_snapshot(PresetId::IdleWorkspace);
    db.seed_snapshot(&snap).expect("seed base snapshot");
    let mut th = snap.threads[0].clone();
    th.id = "th-inc".into();
    th.title = "Long Thread".into();
    th.status = SessionStatus::Streaming;

    let mut items: Vec<TimelineItem> = Vec::new();
    for i in 0..46 {
        items.push(TimelineItem::UserMessage {
            id: format!("u-{i}"),
            text: format!("Prompt #{i}"),
            chips: Vec::new(),
            target_member_handles: Vec::new(),
            timestamp: "2026-12-31T07:00:00Z".into(),
        });
        items.push(TimelineItem::AssistantTurn {
            id: format!("turn-{i}"),
            model_id: "glm-5.3-flash".into(),
            agent_backend: None,
            participant: None,
            task_worktree_id: None,
            thinking: Some(ThinkingBlock {
                text: format!("reasoning-{i}-{}", "x".repeat(256)),
                duration_ms: 500,
                expanded: false,
                is_active: false,
            }),
            work_log: Vec::new(),
            work_log_collapsed: true,
            markdown: format!("Answer #{i}"),
            segments: Vec::new(),
            is_streaming: i == 45,
            duration_ms: 200,
            tokens_in: 100,
            tokens_out: 20,
            cached_tokens: 0,
            cost_usd: 0.0,
        });
    }
    db.commit_thread_and_timeline(&th, &items)
        .expect("seed 92-item thread");

    // 1. In-place streaming update on only the tail turn (index 91).
    let tail_idx = items.len() - 1;
    if let TimelineItem::AssistantTurn { markdown, .. } = &mut items[tail_idx] {
        markdown.push_str(" + streamed delta");
    }
    db.sync_thread_timeline_dirty(&th.id, &items, &[tail_idx])
        .expect("incremental single-row upsert");
    let loaded = db.load_workspace().expect("load").expect("snapshot");
    let tl = &loaded.timelines[&th.id];
    assert_eq!(tl.len(), 92);
    assert!(matches!(
        &tl[tail_idx],
        TimelineItem::AssistantTurn { markdown, .. } if markdown == "Answer #45 + streamed delta"
    ));
    assert!(matches!(
        &tl[0],
        TimelineItem::UserMessage { text, .. } if text == "Prompt #0"
    ));

    // 2. Atomic thread commit + append 2 new rows while collapsing an earlier turn.
    th.status = SessionStatus::Completed;
    if let TimelineItem::AssistantTurn { is_streaming, .. } = &mut items[tail_idx] {
        *is_streaming = false;
    }
    items.push(TimelineItem::UserMessage {
        id: "u-46".into(),
        text: "Follow-up".into(),
        chips: Vec::new(),
        target_member_handles: Vec::new(),
        timestamp: "2026-12-31T07:10:00Z".into(),
    });
    items.push(TimelineItem::AssistantTurn {
        id: "turn-46".into(),
        model_id: "glm-5.3-flash".into(),
        agent_backend: None,
        participant: None,
        task_worktree_id: None,
        thinking: None,
        work_log: Vec::new(),
        work_log_collapsed: true,
        markdown: "Done".into(),
        segments: Vec::new(),
        is_streaming: false,
        duration_ms: 50,
        tokens_in: 50,
        tokens_out: 10,
        cached_tokens: 0,
        cost_usd: 0.0,
    });
    db.commit_thread_and_sync_timeline_dirty(&th, &items, &[tail_idx, 92, 93])
        .expect("atomic incremental append");
    let loaded2 = db.load_workspace().expect("load2").expect("snapshot2");
    assert_eq!(loaded2.timelines[&th.id].len(), 94);
    assert_eq!(
        loaded2.threads.iter().find(|t| t.id == th.id).unwrap().status,
        SessionStatus::Completed
    );

    // 3. Truncation / rollback falls back atomically to full replacement without stale rows.
    items.truncate(4);
    db.sync_thread_timeline_dirty(&th.id, &items, &[3])
        .expect("truncation fallback");
    let loaded3 = db.load_workspace().expect("load3").expect("snapshot3");
    assert_eq!(loaded3.timelines[&th.id].len(), 4);
}

#[test]
fn upsert_thread_updates_project_id_and_seed_snapshot_preserves_tasks_and_milestones() {
    use crate::domain::{
        MilestoneSource, MilestoneStatus, TaskSource, TaskStepStatus, ThreadMilestone,
        ThreadTaskItem,
    };

    let db = DesktopDb::open_in_memory().expect("in-memory db");
    let mut snap = build_preset_snapshot(PresetId::IdleWorkspace);
    // Ensure a second project exists so we can move a thread across projects.
    let second_proj = crate::domain::Project {
        id: "proj-second".into(),
        name: "second-repo".into(),
        root_path: "/tmp/second-repo".into(),
        default_branch: "main".into(),
        git_remote: String::new(),
        collapsed: false,
        module_overrides: Default::default(),
        module_option_overrides: Default::default(),
        remote_host_id: None,
    };
    snap.projects.push(second_proj);
    db.seed_snapshot(&snap).expect("seed initial");

    let mut moved = snap.threads[0].clone();
    let tid = moved.id.clone();

    // Seed a task and a milestone for the thread before re-seeding snapshot.
    db.replace_thread_tasks(
        &tid,
        &[ThreadTaskItem {
            id: "task-keep-1".into(),
            thread_id: tid.clone(),
            title: "Preserve me across seed_snapshot".into(),
            status: TaskStepStatus::InProgress,
            source: TaskSource::User,
            detail: String::new(),
            updated_at_ms: 100,
        }],
    )
    .expect("save task");
    db.replace_thread_milestones(
        &tid,
        &[ThreadMilestone {
            id: "ms-keep-1".into(),
            thread_id: tid.clone(),
            title: "Milestone stays intact".into(),
            status: MilestoneStatus::Active,
            source: MilestoneSource::User,
            checkpoint_git_ref: None,
            reached_at_ms: None,
        }],
    )
    .expect("save milestone");

    // A3.1: upsert_thread must update project_id on conflict.
    moved.project_id = "proj-second".into();
    db.upsert_thread(&moved).expect("upsert moved thread");
    let reloaded = db.load_workspace().expect("load").expect("non-empty");
    assert_eq!(
        reloaded
            .threads
            .iter()
            .find(|t| t.id == tid)
            .expect("thread")
            .project_id,
        "proj-second"
    );

    // A3.2: seed_snapshot must NOT cascade-delete tasks or milestones for surviving threads.
    db.seed_snapshot(&reloaded).expect("re-seed snapshot");
    let all_tasks = db.load_all_thread_tasks().expect("load tasks");
    let all_ms = db.load_all_thread_milestones().expect("load milestones");
    let tasks_after = all_tasks.get(&tid).expect("thread tasks survive");
    let ms_after = all_ms.get(&tid).expect("thread milestones survive");
    assert_eq!(tasks_after.len(), 1);
    assert_eq!(tasks_after[0].id, "task-keep-1");
    assert_eq!(ms_after.len(), 1);
    assert_eq!(ms_after[0].id, "ms-keep-1");
}
