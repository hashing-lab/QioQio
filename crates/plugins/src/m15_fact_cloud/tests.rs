use std::collections::BTreeMap;
use std::sync::Arc;

use qioqio_core::{
    AgentId, AgentStartContext, BudgetLimits, DefaultSessionState, EventLog, ExecutorKind,
    HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, ModelHookContext, PluginContext,
    SessionId, ToolContext,
};
use serde_json::json;

use super::{FactCloudPlugin, FactCloudPluginConfig};

fn test_tool_ctx(ws: &std::path::Path) -> ToolContext {
    ToolContext::new(SessionId::new(), AgentId::from_string("agent-1"), ws.to_path_buf())
}

fn test_plugin_ctx(ws: &std::path::Path) -> PluginContext {
    let event_log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    PluginContext {
        session_id: sid.clone(),
        agent_id: AgentId::from_string("agent-1"),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session: Arc::new(DefaultSessionState::new(
            sid,
            Arc::clone(&event_log),
            BudgetLimits::default(),
            Vec::new(),
        )),
        event_log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    }
}

#[tokio::test]
async fn m15_plugin_tools_end_to_end_and_before_agent_hint() {
    let tmp = tempfile::tempdir().unwrap();
    let facts_dir = tmp.path().join("facts_home");
    let ws = tmp.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();

    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec!["global".to_owned(), "domain/test".to_owned()],
        write_vault: "domain/test".to_owned(),
        inject_session_hint: true,
        max_hint_chars: 1200,
        allow_agent_writes: true,
        subject_hint: None,
        untrusted_repo: false,
        auto_harvest_m14_on_stop: false,
    });

    let tools = plugin.tools();
    assert_eq!(tools.len(), 6);
    let record = tools.iter().find(|t| t.spec().name == "fact_record").unwrap();
    let search = tools.iter().find(|t| t.spec().name == "fact_search").unwrap();
    let feedback = tools.iter().find(|t| t.spec().name == "fact_feedback").unwrap();

    let tctx = test_tool_ctx(&ws);
    let out = record
        .execute(
            json!({
                "kind": "invariant",
                "title": "Buffer boundary invariant",
                "claim": "Header size is bounded to 4096 bytes.",
                "surface": "svc::parser::header",
                "subject": "demo-svc",
                "verification_status": "verified",
                "evidence_locator": "src/parser.rs:42"
            }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "unexpected err: {}", out.content);
    let v: serde_json::Value = serde_json::from_str(&out.content).unwrap();
    // Anti-self-coronation caps agent direct write to Observed!
    assert_eq!(v["verification_status"], "observed");
    let fid = v["fact_id"].as_str().unwrap().to_owned();

    let s_out = search
        .execute(json!({"query": "Buffer boundary", "subject": "demo-svc"}), &tctx)
        .await
        .unwrap();
    assert!(!s_out.is_error);
    assert!(s_out.content.contains(&fid));

    let fb_out = feedback
        .execute(json!({"fact_id": fid, "outcome": "helpful_yield", "note": "saved 10m"}), &tctx)
        .await
        .unwrap();
    assert!(!fb_out.is_error);
    assert!(fb_out.content.contains("\"positive_yield_cnt\": 1"));

    // Cold-start before_agent hint must stay strictly static across fact mutations so shared
    // PrefixStabilityGuard never rejects subsequent subagents, while Turn-1 before_model delivers
    // the live catalog count at the message tail.
    let pctx = test_plugin_ctx(&ws);
    let mut start1 = AgentStartContext {
        static_system_prefix: "System prompt.".to_owned(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start1).await.unwrap();
    assert!(start1.static_system_prefix.contains("[FactCloud M15]"));
    assert!(
        !start1.static_system_prefix.contains("1 active"),
        "static_system_prefix must NOT embed mutable live fact counts: {}",
        start1.static_system_prefix
    );

    let mut msgs1 = Vec::new();
    let mut mask1 = None;
    let mut mctx1 = ModelHookContext {
        step: 0,
        static_system_prefix: &start1.static_system_prefix,
        messages: &mut msgs1,
        tools: &[],
        visible_tool_mask: &mut mask1,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx1).await.unwrap();
    assert_eq!(msgs1.len(), 1);
    assert!(msgs1[0].content.contains("[FactCloud M15 Catalog]"));
    assert!(msgs1[0].content.contains("1 active"));

    // Turn 2 (`step == 1`) must not re-inject the Turn-1 catalog message.
    let mut msgs2 = Vec::new();
    let mut mask2 = None;
    let mut mctx2 = ModelHookContext {
        step: 1,
        static_system_prefix: &start1.static_system_prefix,
        messages: &mut msgs2,
        tools: &[],
        visible_tool_mask: &mut mask2,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx2).await.unwrap();
    assert!(msgs2.is_empty());

    // Recording a second fact mid-campaign must keep `before_agent` static_system_prefix byte-identical
    // while Turn-1 `before_model` for a new sibling session reflects `2 active`.
    let out2 = record
        .execute(
            json!({
                "kind": "mechanism",
                "title": "Second mechanism",
                "claim": "Admin socket is world-writable.",
                "surface": "svc::admin::sock",
                "subject": "demo-svc-2",
                "evidence_locator": "src/admin.rs:10"
            }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!out2.is_error);

    let pctx_b = test_plugin_ctx(&ws);
    let mut start2 = AgentStartContext {
        static_system_prefix: "System prompt.".to_owned(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx_b, &mut start2).await.unwrap();
    assert_eq!(
        start1.static_system_prefix, start2.static_system_prefix,
        "subsequent subagents must receive byte-identical static_system_prefix after fact writes"
    );

    // `--resume` starts with a fresh before_agent and step >= 1 (e.g. step == 5): must inject once.
    let mut msgs_b = Vec::new();
    let mut mask_b = None;
    let mut mctx_b = ModelHookContext {
        step: 5,
        static_system_prefix: &start2.static_system_prefix,
        messages: &mut msgs_b,
        tools: &[],
        visible_tool_mask: &mut mask_b,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx_b, &mut mctx_b).await.unwrap();
    assert_eq!(msgs_b.len(), 1);
    assert!(msgs_b[0].content.contains("2 active"));

    let mut msgs_b2 = Vec::new();
    let mut mask_b2 = None;
    let mut mctx_b2 = ModelHookContext {
        step: 6,
        static_system_prefix: &start2.static_system_prefix,
        messages: &mut msgs_b2,
        tools: &[],
        visible_tool_mask: &mut mask_b2,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx_b, &mut mctx_b2).await.unwrap();
    assert!(msgs_b2.is_empty());
}

#[tokio::test]
async fn m15_blocks_workspace_nested_facts_dir_in_untrusted_repo_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("untrusted_target");
    let nested = ws.join(".qioqio/facts");
    std::fs::create_dir_all(&nested).unwrap();

    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: nested,
        read_vaults: vec!["global".to_owned()],
        write_vault: "global".to_owned(),
        inject_session_hint: true,
        max_hint_chars: 1200,
        allow_agent_writes: false,
        subject_hint: None,
        untrusted_repo: true,
        auto_harvest_m14_on_stop: false,
    });

    // Read-only mode omits write tools
    assert_eq!(plugin.tools().len(), 3);
    let search = plugin.tools().into_iter().find(|t| t.spec().name == "fact_search").unwrap();
    let res = search
        .execute(json!({"query": "anything"}), &test_tool_ctx(&ws))
        .await
        .unwrap();
    assert!(res.is_error);
    assert!(res.content.contains("untrusted workspace"));
}

#[tokio::test]
async fn m15_after_agent_auto_harvests_m14_blackboard_when_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let facts_dir = tmp.path().join("facts_home");
    let ws = tmp.path().join("workspace");
    let bb_dir = ws.join(".qioqio");
    std::fs::create_dir_all(&bb_dir).unwrap();
    let bb_path = bb_dir.join("blackboard.db");

    {
        let conn = rusqlite::Connection::open(&bb_path).unwrap();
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
                "frontier/invariant/inv_auto",
                json!({
                    "key": "session_limit",
                    "rule": "Parser rejects frames larger than 32 KiB.",
                    "retired": false
                })
                .to_string(),
                "synth",
                "2026-12-18T00:00:00Z",
            ),
        )
        .unwrap();
    }

    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec!["global".to_owned(), "engagement/auto".to_owned()],
        write_vault: "engagement/auto".to_owned(),
        inject_session_hint: false,
        max_hint_chars: 1200,
        allow_agent_writes: true,
        subject_hint: Some("demo-parser".to_owned()),
        untrusted_repo: false,
        auto_harvest_m14_on_stop: true,
    });

    let pctx = test_plugin_ctx(&ws);
    let mut outcome = qioqio_core::AgentRunOutcome {
        task_id: qioqio_core::TaskId::new(),
        agent_id: pctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        final_output: "done".to_owned(),
        steps: 1,
        usage: qioqio_core::TokenUsage::default(),
        head_event_id: None,
        verified: true,
        termination: qioqio_core::RunTermination::Completed,
    };
    plugin.after_agent(&pctx, &mut outcome).await.unwrap();

    let store = qioqio_facts::FactStore::open_dir(&facts_dir).unwrap();
    let stats = store.stats(Some("engagement/auto")).unwrap();
    assert_eq!(stats.total_facts, 1);
}

#[test]
fn m15_tool_specs_emit_valid_json_schema_object_properties() {
    let tmp = tempfile::tempdir().unwrap();
    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: tmp.path().join("facts"),
        allow_agent_writes: true,
        ..FactCloudPluginConfig::default()
    });
    let specs: Vec<_> = plugin.tools().into_iter().map(|t| t.spec()).collect();
    assert_eq!(specs.len(), 6);
    for spec in &specs {
        assert_eq!(
            spec.parameters_schema.get("type"),
            Some(&json!("object")),
            "tool '{}' must declare root type=object",
            spec.name
        );
        assert!(
            spec.parameters_schema
                .get("properties")
                .and_then(|v| v.as_object())
                .is_some(),
            "tool '{}' must nest parameters under 'properties'",
            spec.name
        );
        // Reserved JSON Schema keyword `title` must never collide with the `title` parameter at root.
        assert!(
            !spec.parameters_schema.contains_key("title"),
            "tool '{}' leaked parameter 'title' to JSON Schema root",
            spec.name
        );
    }
    let rec = specs.iter().find(|s| s.name == "fact_record").unwrap();
    let props = rec.parameters_schema["properties"].as_object().unwrap();
    assert!(props.contains_key("title"));
    assert!(props.contains_key("claim"));
    assert!(props.contains_key("kind"));
}

#[tokio::test]
async fn m15_read_only_mode_omits_write_tools_and_write_hints() {
    use crate::state_bridge::DigestAnchorProvider;

    let tmp = tempfile::tempdir().unwrap();
    let facts_dir = tmp.path().join("facts_home");
    let ws = tmp.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();

    // Seed one active fact so render_digest_anchor also emits an anchor.
    let seed_store = qioqio_facts::FactStore::open_dir(&facts_dir).unwrap();
    seed_store
        .record_fact(qioqio_facts::NewFactInput {
            vault: "domain/cyber".to_owned(),
            visibility: qioqio_facts::Visibility::Private,
            kind: qioqio_facts::FactKind::Invariant,
            title: "Read-only seed".to_owned(),
            claim: "Reverse proxy normalizes duplicate slashes before auth.".to_owned(),
            excerpt: None,
            surface: "edge::proxy".to_owned(),
            dimension: qioqio_facts::AnalysisAspect::StructureAndSurface,
            sub_anchors: vec![],
            scope: qioqio_facts::ScopeSpec::default(),
            testability: qioqio_facts::Testability::TestableNow,
            requested_status: Some(qioqio_facts::VerificationStatus::Verified),
            lifecycle: None,
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: qioqio_facts::OutcomeClass::TargetBehavior,
            wait_condition: None,
            skill_refs: vec![],
            tags: vec![],
            origin: qioqio_facts::OriginRef::human("tester"),
            evidence: vec![],
            host_verified_evidence: true,
            source_bundle_id: None,
            ext: BTreeMap::new(),
        })
        .unwrap();

    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir,
        read_vaults: vec!["global".to_owned(), "domain/cyber".to_owned()],
        write_vault: "engagement/cyber".to_owned(),
        inject_session_hint: true,
        max_hint_chars: 1200,
        allow_agent_writes: false,
        subject_hint: None,
        untrusted_repo: true,
        auto_harvest_m14_on_stop: true,
    });

    let tool_names: Vec<String> = plugin.tools().into_iter().map(|t| t.spec().name).collect();
    assert_eq!(tool_names, vec!["fact_search", "fact_get", "fact_graph"]);

    let pctx = test_plugin_ctx(&ws);
    let mut start = AgentStartContext {
        static_system_prefix: "base".to_owned(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start).await.unwrap();
    assert!(start.static_system_prefix.contains("(read-only)"));
    assert!(!start.static_system_prefix.contains("fact_record"));
    assert!(!start.static_system_prefix.contains("write_vault"));

    let mut msgs = Vec::new();
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: &start.static_system_prefix,
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx).await.unwrap();
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].content.contains("(read-only)"));
    assert!(!msgs[0].content.contains("write_vault"));

    let anchor = plugin
        .render_digest_anchor(&pctx)
        .await
        .unwrap()
        .expect("non-empty anchor");
    assert!(anchor.contains("(read-only)"));
    assert!(!anchor.contains("write_vault"));
}
