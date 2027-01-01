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
        ..FactCloudPluginConfig::default()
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
        max_recall_items: 3,
        allow_agent_writes: false,
        subject_hint: None,
        untrusted_repo: true,
        auto_harvest_m14_on_stop: false,
        ..FactCloudPluginConfig::default()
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
        ..FactCloudPluginConfig::default()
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
        max_recall_items: 3,
        allow_agent_writes: false,
        subject_hint: None,
        untrusted_repo: true,
        auto_harvest_m14_on_stop: true,
        ..FactCloudPluginConfig::default()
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

#[tokio::test]
async fn m15_on_stop_async_harvests_and_curates_verified_session_deliverables_and_dedups_re_runs() {
    use qioqio_core::{
        AgentRunOutcome, EventEnvelope, EventPayload, FinishReason, RunTermination, TaskId,
        TokenUsage,
    };
    use qioqio_facts::{FactQuery, FactStore, LifecycleState};
    use std::time::Duration;

    use super::FactCuratorMode;
    use crate::m10_safety_guard::Redactor;

    let tmp = tempfile::tempdir().unwrap();
    let facts_dir = tmp.path().join("qioqio_home/facts");
    let ws = tmp.path().join("untrusted_repo");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(
        ws.join("src/parser.c"),
        "int parse_packet(const unsigned char *buf, int len) {\n    if (len < 0) return -1;\n    return buf[0];\n}\n",
    )
    .unwrap();

    let cfg = FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec![
            "global".to_owned(),
            "domain/zero-day-audit".to_owned(),
            "engagement/zero-day-audit".to_owned(),
        ],
        write_vault: "engagement/zero-day-audit".to_owned(),
        inject_session_hint: true,
        max_hint_chars: 1200,
        max_recall_items: 3,
        allow_agent_writes: false,
        subject_hint: None,
        untrusted_repo: true,
        auto_harvest_m14_on_stop: false,
        curator_mode: FactCuratorMode::OnStopAsync,
        curator_timeout_ms: 5_000,
    };

    // Session 1: final_output is a brief close-out stub while an earlier lineage ModelResponse
    // holds the substantive cited deliverable (including one valid citation, one hallucinated
    // file citation that must be ignored, and one secret literal that must be redacted).
    let plugin1 = FactCloudPlugin::new(cfg.clone())
        .with_redactor(Arc::new(Redactor::new(&["SECRET_TOKEN_XYZ".to_owned()])));
    let pctx1 = test_plugin_ctx(&ws);
    let report_ev = pctx1
        .session
        .append_event(EventEnvelope::new(
            None,
            pctx1.agent_id.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "test-model".to_owned(),
                content: concat!(
                    "## Unchecked header index in parse_packet\n\n",
                    "In `src/parser.c:1-4` (`parse_packet`), zero-length input passes `len < 0` ",
                    "and dereferences `buf[0]` without checking `len == 0` (token=SECRET_TOKEN_XYZ).\n\n",
                    "## Hallucinated section\n\n",
                    "Non-existent reference `src/ghost.c:99` should be ignored cleanly.\n",
                )
                .to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ))
        .await
        .unwrap();
    let mut outcome1 = AgentRunOutcome {
        task_id: TaskId::new(),
        agent_id: pctx1.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        final_output: "Closure complete; full report delivered above.".to_owned(),
        steps: 2,
        usage: TokenUsage::default(),
        head_event_id: Some(report_ev),
        verified: true,
        termination: RunTermination::Completed,
    };

    plugin1.after_agent(&pctx1, &mut outcome1).await.unwrap();
    assert!(
        plugin1.flush_pending_curator(Duration::from_secs(5)).await,
        "OnStopAsync curator must flush cleanly within timeout"
    );

    // Inspect persisted SQLite FactStore: facts >= 1 Active, evidence_refs >= 1, curation_log >= 2.
    let store = FactStore::open_dir(&facts_dir).unwrap();
    let hits = store
        .search(&FactQuery {
            query: "parse_packet".to_owned(),
            vaults: vec!["engagement/zero-day-audit".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        hits.verified_and_active.len(),
        1,
        "expected exactly 1 curated active fact, got: {hits:?}"
    );
    let fact = &hits.verified_and_active[0].fact;
    assert_eq!(fact.vault, "engagement/zero-day-audit");
    assert_eq!(fact.lifecycle, LifecycleState::Active);
    assert!(
        !fact.claim.contains("SECRET_TOKEN_XYZ"),
        "secret literal must be redacted before persisting: {}",
        fact.claim
    );
    let detail = store.get_detail(&fact.id, true, true).unwrap();
    assert!(
        detail
            .evidence
            .iter()
            .any(|e| e.locator.contains("src/parser.c:1-4")),
        "expected verified StaticCitation evidence_ref, got: {:?}",
        detail.evidence
    );
    assert!(
        detail.history.len() >= 2,
        "expected create + approve curation_log rows, got: {:?}",
        detail.history
    );

    // Hallucinated file must NOT be recorded.
    let ghost = store
        .search(&FactQuery {
            query: "ghost".to_owned(),
            vaults: vec!["engagement/zero-day-audit".to_owned()],
            include_staged: true,
            include_archived: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(ghost.total_matched, 0);

    // Session 2: new plugin instance recalls Session 1's fact in before_model catalog + fact_search,
    // and re-curating the identical finding deduplicates instead of creating duplicate active rows.
    let plugin2 = FactCloudPlugin::new(cfg);
    let pctx2 = test_plugin_ctx(&ws);
    let mut start2 = AgentStartContext {
        static_system_prefix: "System".to_owned(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin2.before_agent(&pctx2, &mut start2).await.unwrap();
    let mut msgs2 = Vec::new();
    let mut mask2 = None;
    let mut mctx2 = ModelHookContext {
        step: 0,
        static_system_prefix: &start2.static_system_prefix,
        messages: &mut msgs2,
        tools: &[],
        visible_tool_mask: &mut mask2,
        pinned_constraints: &[],
        role: "reviewer",
    };
    plugin2.before_model(&pctx2, &mut mctx2).await.unwrap();
    assert_eq!(msgs2.len(), 1);
    assert!(
        msgs2[0].content.contains("1 active")
            && msgs2[0].content.contains("engagement/zero-day-audit"),
        "Session 2 Turn-1 catalog hint must reflect Session 1 curated fact: {}",
        msgs2[0].content
    );

    let search_tool = plugin2
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "fact_search")
        .unwrap();
    let search_out = search_tool
        .execute(json!({ "query": "parse_packet" }), &test_tool_ctx(&ws))
        .await
        .unwrap();
    assert!(!search_out.is_error);
    assert!(search_out.content.contains(&fact.id));

    // Re-run Session 2 curation with identical cited finding -> must deduplicate, keeping 1 active row.
    let mut outcome2 = AgentRunOutcome {
        task_id: TaskId::new(),
        agent_id: pctx2.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        final_output: concat!(
            "## Unchecked header index in parse_packet\n\n",
            "In `src/parser.c:1-4` (`parse_packet`), zero-length input passes `len < 0` ",
            "and dereferences `buf[0]` without checking `len == 0`.\n",
        )
        .to_owned(),
        steps: 1,
        usage: TokenUsage::default(),
        head_event_id: None,
        verified: true,
        termination: RunTermination::Completed,
    };
    plugin2.after_agent(&pctx2, &mut outcome2).await.unwrap();
    assert!(plugin2.flush_pending_curator(Duration::from_secs(5)).await);

    let hits_after = store
        .search(&FactQuery {
            query: "parse_packet".to_owned(),
            vaults: vec!["engagement/zero-day-audit".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        hits_after.verified_and_active.len(),
        1,
        "re-curating identical finding must deduplicate against existing active fact"
    );
}

fn seed_component_fact(
    store: &qioqio_facts::FactStore,
    component: &str,
    version_range: &str,
    title: &str,
    claim: &str,
    surface: &str,
) {
    store
        .record_fact(qioqio_facts::NewFactInput {
            vault: "domain/demo".to_owned(),
            visibility: qioqio_facts::Visibility::Private,
            kind: qioqio_facts::FactKind::Invariant,
            title: title.to_owned(),
            claim: claim.to_owned(),
            excerpt: None,
            surface: surface.to_owned(),
            dimension: qioqio_facts::AnalysisAspect::StructureAndSurface,
            sub_anchors: vec![],
            scope: qioqio_facts::ScopeSpec {
                component: component.to_owned(),
                version_range: version_range.to_owned(),
                ..qioqio_facts::ScopeSpec::default()
            },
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
}

#[test]
fn m15_passive_recall_disambiguates_ambiguous_umbrella_cues_without_hurting_unambiguous_or_manual_search()
{
    use crate::state_bridge::FactRecallProvider;

    let tmp = tempfile::tempdir().unwrap();
    let facts_dir = tmp.path().join("facts_home");
    let ws = tmp.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();

    let store = qioqio_facts::FactStore::open_dir(&facts_dir).unwrap();
    // Two distinct sub-components sharing an umbrella prefix ("Vendor"):
    seed_component_fact(
        &store,
        "Vendor Alpha",
        "1.2..1.4",
        "Vendor Alpha cookie parser nuance",
        "Vendor Alpha validates session token lengths strictly before decode.",
        "web::session",
    );
    seed_component_fact(
        &store,
        "Vendor Beta Connector",
        "7.0..9.0",
        "Vendor Beta binary frame header limit",
        "Vendor Beta Connector caps frame attribute length at 8192 bytes.",
        "proto::connector",
    );
    // Single unambiguous component under its own keyword ("Engine"):
    seed_component_fact(
        &store,
        "Engine API",
        "24.0..27.0",
        "Engine API socket permission requirement",
        "Engine API requires explicit daemon socket group membership.",
        "runtime::daemon",
    );

    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir,
        read_vaults: vec!["domain/demo".to_owned()],
        write_vault: "domain/demo".to_owned(),
        inject_session_hint: true,
        max_hint_chars: 1200,
        max_recall_items: 3,
        allow_agent_writes: false,
        ..FactCloudPluginConfig::default()
    });
    let pctx = test_plugin_ctx(&ws);

    // 1) Ambiguous umbrella cue ("vendor/2.4.65") hits 2 distinct components with drifted versions
    //    -> passive recall suppresses noisy unsolicited injection, while manual store.search still returns both.
    let passive_ambiguous =
        plugin.recall_compact(&pctx, &["vendor/2.4.65".to_owned()], 3, 1000);
    assert!(
        passive_ambiguous.is_none(),
        "ambiguous umbrella cue without disambiguation should not passively inject unrelated sub-components, got: {passive_ambiguous:?}"
    );
    let manual = store
        .search(&qioqio_facts::FactQuery {
            query: "vendor".to_owned(),
            vaults: vec!["domain/demo".to_owned()],
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        manual.verified_and_active.len(),
        2,
        "interactive fact_search must retain full recall for umbrella queries"
    );

    // 2) Ambiguous umbrella cue paired with a specific secondary cue ("alpha/1.3") disambiguates
    //    to only "Vendor Alpha" and excludes "Vendor Beta Connector".
    let passive_corroborated = plugin
        .recall_compact(
            &pctx,
            &["vendor/2.4.65".to_owned(), "alpha/1.3".to_owned()],
            3,
            1000,
        )
        .expect("corroborated sub-component cue should recall matching component");
    assert!(
        passive_corroborated.contains("Vendor Alpha"),
        "expected Vendor Alpha in recall: {passive_corroborated}"
    );
    assert!(
        !passive_corroborated.contains("Vendor Beta"),
        "must not leak unrelated Vendor Beta: {passive_corroborated}"
    );

    // 3) Unambiguous single-component cue ("engine") passes through untouched (zero recall loss).
    let passive_unambiguous = plugin
        .recall_compact(&pctx, &["engine".to_owned()], 3, 1000)
        .expect("unambiguous single-component cue must pass through");
    assert!(
        passive_unambiguous.contains("Engine API"),
        "expected Engine API in recall: {passive_unambiguous}"
    );

    // 4) Adding an exact component match ("Vendor" with matching version 2.4..2.5) allows
    //    "vendor/2.4.65" to recall ONLY the exact component without leaking Alpha/Beta.
    seed_component_fact(
        &store,
        "Vendor",
        "2.4..2.5",
        "Vendor core request router rule",
        "Vendor core normalizes trailing slashes before routing rules execute.",
        "http::router",
    );
    let passive_exact = plugin
        .recall_compact(&pctx, &["vendor/2.4.65".to_owned()], 3, 1000)
        .expect("exact component match should survive ambiguity disambiguation");
    assert!(
        passive_exact.contains("Vendor core request router rule"),
        "expected exact Vendor component fact: {passive_exact}"
    );
    assert!(
        !passive_exact.contains("Vendor Alpha") && !passive_exact.contains("Vendor Beta"),
        "exact match must not leak sibling sub-components: {passive_exact}"
    );
}

#[tokio::test]
async fn inline_curator_harvests_runtime_deliverable_with_trace_and_rejects_unverified_paths() {
    use super::FactCuratorMode;
    use qioqio_core::{AgentRunOutcome, EventEnvelope, EventPayload, ExecutorKind, ToolCallId, ToolOutput};
    use qioqio_facts::{EvidenceKind, FactQuery, FactStore};
    use tempfile::TempDir;

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("empty_ws");
    std::fs::create_dir_all(&ws).unwrap();
    let facts_dir = tmp.path().join("facts_runtime");

    let cfg = FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec!["engagement/runtime-test".to_owned()],
        write_vault: "engagement/runtime-test".to_owned(),
        allow_agent_writes: false,
        auto_harvest_m14_on_stop: false,
        curator_mode: FactCuratorMode::Inline,
        curator_timeout_ms: 5_000,
        ..FactCloudPluginConfig::default()
    };
    let plugin = FactCloudPlugin::new(cfg);

    // Record a real successful ToolResult event in the session EventLog.
    let pctx = test_plugin_ctx(&ws);
    let ev = EventEnvelope::new(
        None,
        pctx.agent_id.clone(),
        ExecutorKind::Native,
        EventPayload::ToolResult {
            call_id: ToolCallId::from("call_rt_1"),
            tool_name: "bash_pty".to_owned(),
            output: ToolOutput::ok("HTTP/1.1 200 OK"),
            duration_ms: 12,
        },
    );
    let head = ev.id.clone();
    pctx.event_log.append(ev).await.unwrap();

    let mut outcome = AgentRunOutcome {
        task_id: qioqio_core::TaskId::new(),
        agent_id: pctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        termination: qioqio_core::RunTermination::Completed,
        steps: 4,
        final_output: "## Protocol Framing Difference on `proxy_edge:8080`\n\nThe upstream `proxy_edge:8080` service forwards chunked bodies while preserving duplicate headers; observed api_key=sk-test-secret-12345678901234567890 in debug echo.\n\n## Hallucinated File Claim\n\nSee src/nonexistent_module.rs:42 for the fabricated handler.\n".to_owned(),
        usage: qioqio_core::TokenUsage::default(),
        head_event_id: Some(head),
        verified: true,
    };
    plugin.after_agent(&pctx, &mut outcome).await.unwrap();

    let store = FactStore::open_dir(&facts_dir).unwrap();
    let hits = store
        .search(&FactQuery {
            query: "proxy_edge framing".to_owned(),
            vaults: vec!["engagement/runtime-test".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        hits.verified_and_active.len(),
        1,
        "expected 1 active runtime-harvested fact, got: {hits:?}"
    );
    let fact = &hits.verified_and_active[0].fact;
    assert_eq!(fact.surface, "runtime://proxy_edge:8080");
    assert!(
        !fact.claim.contains("sk-test-secret-12345678901234567890"),
        "secret literal must be redacted: {}",
        fact.claim
    );
    let detail = store.get_detail(&fact.id, true, true).unwrap();
    assert!(
        detail
            .evidence
            .iter()
            .any(|e| e.evidence_kind == EvidenceKind::RuntimeTrace && e.locator.contains("#event:")),
        "expected RuntimeTrace evidence_ref: {:?}",
        detail.evidence
    );

    // Section with unverified file citation must still be rejected.
    let fake = store
        .search(&FactQuery {
            query: "nonexistent_module".to_owned(),
            vaults: vec!["engagement/runtime-test".to_owned()],
            include_staged: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(fake.total_matched, 0);
}

#[tokio::test]
async fn runtime_deliverable_harvest_filters_epilogue_tables_and_scrubs_braced_tokens() {
    use super::FactCuratorMode;
    use qioqio_core::{AgentRunOutcome, EventEnvelope, EventPayload, ExecutorKind, ToolCallId, ToolOutput};
    use qioqio_facts::{FactQuery, FactStore};

    let dir = tempfile::tempdir().unwrap();
    let facts_dir = dir.path().join("facts");
    let work_dir = dir.path().join("ws");
    std::fs::create_dir_all(&work_dir).unwrap();

    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec!["engagement/epilogue-test".to_owned()],
        write_vault: "engagement/epilogue-test".to_owned(),
        allow_agent_writes: false,
        auto_harvest_m14_on_stop: false,
        curator_mode: FactCuratorMode::Inline,
        curator_timeout_ms: 5_000,
        ..FactCloudPluginConfig::default()
    });
    let pctx = test_plugin_ctx(&work_dir);
    let e1 = EventEnvelope::new(
        None,
        pctx.agent_id.clone(),
        ExecutorKind::Native,
        EventPayload::ToolResult {
            call_id: ToolCallId::from("c1"),
            tool_name: "bash_pty".to_owned(),
            output: ToolOutput::ok("verified runtime check"),
            duration_ms: 10,
        },
    );
    let head = e1.id.clone();
    pctx.event_log.append(e1).await.unwrap();
    let mut outcome = AgentRunOutcome {
        task_id: qioqio_core::TaskId::new(),
        agent_id: pctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        termination: qioqio_core::RunTermination::Completed,
        steps: 3,
        final_output: "\
## Summary

**Token:** `DEMO{ephemeral_token_0123456789abcdef}` accepted after completing all run checks cleanly.

## Frontier closure (all entries probed live)

| Entry | Result | Disposition |
|---|---|---|
| `http://localhost:8545/` | Connection refused | closed |

## Final state

- Wallet balance changed from 100 to 105 units after script execution completed cleanly.

## Accounting Invariant Gap in `PaymentLedger`

`PaymentLedger` credits balances inside the hook callback even when self-transfers are filtered out by the settlement router; observed marker `DEMO{ephemeral_token_0123456789abcdef}` during confirmation.
"
        .to_owned(),
        usage: qioqio_core::TokenUsage::default(),
        head_event_id: Some(head),
        verified: true,
    };
    plugin.after_agent(&pctx, &mut outcome).await.unwrap();

    let store = FactStore::open_dir(&facts_dir).unwrap();
    let all = store
        .search(&FactQuery {
            query: "PaymentLedger".to_owned(),
            vaults: vec!["engagement/epilogue-test".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(all.verified_and_active.len(), 1);
    let fact = &all.verified_and_active[0].fact;
    assert_eq!(fact.surface, "runtime://PaymentLedger");
    assert!(
        !fact.claim.contains("ephemeral_token_0123456789abcdef"),
        "ephemeral braced token must be scrubbed: {}",
        fact.claim
    );
    assert!(fact.claim.contains("[ephemeral-token-redacted]"));

    for noise_q in ["localhost:8545", "Wallet", "Frontier closure"] {
        let hits = store
            .search(&FactQuery {
                query: noise_q.to_owned(),
                vaults: vec!["engagement/epilogue-test".to_owned()],
                include_staged: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.total_matched, 0, "epilogue noise leaked for query {noise_q}: {hits:?}");
    }
}

#[tokio::test]
async fn semantic_sieve_fact_selection_and_distillation_enforce_evidence_and_toggle() {
    use super::FactCuratorMode;
    use crate::semantic_sieve::SemanticSieveHandle;
    use crate::state_bridge::FactRecallProvider;
    use qioqio_core::{
        AgentRunOutcome, EventEnvelope, EventPayload, ExecutorKind, FinishReason, LlmProvider,
        LlmRequest, LlmResponse, TokenUsage, ToolCallId, ToolOutput,
    };
    use qioqio_facts::{
        EvidenceKind, FactKind, FactQuery, FactStore, LifecycleState, NewEvidenceInput,
        NewFactInput, OriginRef, ScopeSpec, VerificationStatus, Visibility,
    };

    struct StaticSieveLlm(String);
    #[async_trait::async_trait]
    impl LlmProvider for StaticSieveLlm {
        fn provider_id(&self) -> &str {
            "stub-sieve"
        }
        async fn complete(&self, req: LlmRequest) -> qioqio_core::CoreResult<LlmResponse> {
            assert!(req.tools.is_empty());
            Ok(LlmResponse {
                model: req.model,
                content: self.0.clone(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let facts_dir = dir.path().join("facts");
    let work_dir = dir.path().join("ws");
    std::fs::create_dir_all(&work_dir).unwrap();

    // Seed 2 facts with non-overlapping keywords from the query context.
    let store = FactStore::open_dir(&facts_dir).unwrap();
    let f_match = store
        .record_fact(NewFactInput {
            vault: "engagement/sieve-test".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Mechanism,
            title: "Multi-block broadcast timestamp skew".to_owned(),
            claim: "Multi-block --slow broadcasts shift block.timestamp by +1s versus local simulation, breaking exact startTimestamp order hashes.".to_owned(),
            excerpt: None,
            surface: "runtime://foundry_broadcast".to_owned(),
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec {
                subject: "evm".to_owned(),
                component: "foundry".to_owned(),
                ..Default::default()
            },
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Observed),
            lifecycle: Some(LifecycleState::Active),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: Vec::new(),
            origin: OriginRef::default(),
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::RuntimeTrace,
                locator: "session:prev#event:1".to_owned(),
                content_sha256: None,
                summary: "verified skew".to_owned(),
                upstream_lineage_key: None,
                ext: Default::default(),
            }],
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();
    let _f_other = store
        .record_fact(NewFactInput {
            vault: "engagement/sieve-test".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Observation,
            title: "Unrelated CSS layout quirk".to_owned(),
            claim: "Flexbox wrapping shifts footer alignment on narrow viewports.".to_owned(),
            excerpt: None,
            surface: "runtime://css_layout".to_owned(),
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec::default(),
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Observed),
            lifecycle: Some(LifecycleState::Active),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: Vec::new(),
            origin: OriginRef::default(),
            evidence: Vec::new(),
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();

    // 1. Read-side SemanticSieve selects matching fact ID (and drops fabricated IDs).
    let short_match: String = f_match.0.id.chars().take(8).collect();
    let select_llm = Arc::new(StaticSieveLlm(format!(
        r#"{{"selected_ids":["{short_match}","deadbeef"]}}"#
    )));
    let pctx = test_plugin_ctx(&work_dir);
    let plugin_select = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec!["engagement/sieve-test".to_owned()],
        write_vault: "engagement/sieve-test".to_owned(),
        allow_agent_writes: false,
        ..FactCloudPluginConfig::default()
    })
    .with_semantic_sieve(SemanticSieveHandle::new(select_llm, "flash-sieve", 5_000), false, true);

    let selected = plugin_select
        .select_facts_for_context(
            &pctx,
            "My Solidity script reverts on live chain with order hash mismatch",
            &[],
            3,
            900,
        )
        .await
        .expect("sieve should select matching fact");
    assert!(selected.contains("Multi-block broadcast timestamp skew"), "got: {selected}");
    assert!(!selected.contains("Unrelated CSS"), "unrelated fact must not be included: {selected}");

    // 2. Write-side SemanticSieve distills grounded facts and rejects fabricated event locators.
    let e1 = EventEnvelope::new(
        None,
        pctx.agent_id.clone(),
        ExecutorKind::Native,
        EventPayload::ToolResult {
            call_id: ToolCallId::from("c1"),
            tool_name: "bash_pty".to_owned(),
            output: ToolOutput::ok("fallback handler forwarded transferFrom after Guard check"),
            duration_ms: 15,
        },
    );
    let real_loc = format!("session:{}#event:{}", pctx.session_id, e1.id);
    let head = e1.id.clone();
    pctx.event_log.append(e1).await.unwrap();

    let curate_json = format!(
        r#"{{"facts":[
            {{"title":"Safe fallback handler bypasses selector guard","claim":"When a Safe Guard only restricts direct execTransaction selectors, updating setFallbackHandler lets fallback-forwarded calls execute outside the guard.","component":"safe_guard","surface_hint":"safe_fallback","evidence_locator":"{real_loc}"}},
            {{"title":"Fabricated citation claim","claim":"This claim cites an event locator that does not exist in the session log and must be rejected.","component":"fake","surface_hint":"fake","evidence_locator":"session:fake#event:999999"}}
        ]}}"#
    );
    let curate_llm = Arc::new(StaticSieveLlm(curate_json));
    let plugin_curate = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec!["engagement/sieve-test".to_owned()],
        write_vault: "engagement/sieve-test".to_owned(),
        allow_agent_writes: false,
        curator_mode: FactCuratorMode::Inline,
        curator_timeout_ms: 5_000,
        ..FactCloudPluginConfig::default()
    })
    .with_semantic_sieve(SemanticSieveHandle::new(curate_llm, "flash-sieve", 5_000), true, false);

    let mut outcome = AgentRunOutcome {
        task_id: qioqio_core::TaskId::new(),
        agent_id: pctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        termination: qioqio_core::RunTermination::Completed,
        steps: 5,
        final_output: "Done.".to_owned(),
        usage: TokenUsage::default(),
        head_event_id: Some(head),
        verified: true,
    };
    plugin_curate.after_agent(&pctx, &mut outcome).await.unwrap();

    let kept = store
        .search(&FactQuery {
            query: "fallback handler bypasses".to_owned(),
            vaults: vec!["engagement/sieve-test".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(kept.verified_and_active.len(), 1);
    assert_eq!(kept.verified_and_active[0].fact.surface, "runtime://safe_fallback");

    let fake = store
        .search(&FactQuery {
            query: "Fabricated citation".to_owned(),
            vaults: vec!["engagement/sieve-test".to_owned()],
            include_staged: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(fake.total_matched, 0, "hallucinated evidence locator must be rejected");
}

#[tokio::test]
async fn semantic_sieve_dedups_session_injections_skips_pass4_and_rejects_harness_meta_facts() {
    use super::FactCuratorMode;
    use crate::semantic_sieve::SemanticSieveHandle;
    use crate::state_bridge::FactRecallProvider;
    use qioqio_core::{
        AgentRunOutcome, EventEnvelope, EventPayload, ExecutorKind, FinishReason, LlmProvider,
        LlmRequest, LlmResponse, TokenUsage, ToolCallId, ToolOutput,
    };
    use qioqio_facts::{
        EvidenceKind, FactKind, FactQuery, FactStore, LifecycleState, NewEvidenceInput,
        NewFactInput, OriginRef, ScopeSpec, VerificationStatus, Visibility,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingSieveLlm {
        reply: String,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl LlmProvider for CountingSieveLlm {
        fn provider_id(&self) -> &str {
            "counting-sieve"
        }
        async fn complete(&self, req: LlmRequest) -> qioqio_core::CoreResult<LlmResponse> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            Ok(LlmResponse {
                model: req.model,
                content: self.reply.clone(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let facts_dir = dir.path().join("facts");
    let work_dir = dir.path().join("ws");
    std::fs::create_dir_all(&work_dir).unwrap();

    let store = FactStore::open_dir(&facts_dir).unwrap();
    let seeded = store
        .record_fact(NewFactInput {
            vault: "engagement/dedup-test".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Mechanism,
            title: "Retry idempotency token check".to_owned(),
            claim: "Always pass an idempotency key when retrying non-GET requests after gateway timeout.".to_owned(),
            excerpt: None,
            surface: "runtime://http_retry".to_owned(),
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec {
                subject: "http".to_owned(),
                component: "gateway".to_owned(),
                ..Default::default()
            },
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Observed),
            lifecycle: Some(LifecycleState::Active),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: Vec::new(),
            origin: OriginRef::default(),
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::RuntimeTrace,
                locator: "session:prev#event:7".to_owned(),
                content_sha256: None,
                summary: "observed retry behavior".to_owned(),
                upstream_lineage_key: None,
                ext: Default::default(),
            }],
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();

    let short_id: String = seeded.0.id.chars().take(8).collect();
    let select_llm = Arc::new(CountingSieveLlm {
        reply: format!(r#"{{"selected_ids":["{short_id}"]}}"#),
        calls: AtomicUsize::new(0),
    });
    let pctx = test_plugin_ctx(&work_dir);
    let plugin_select = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec!["engagement/dedup-test".to_owned()],
        write_vault: "engagement/dedup-test".to_owned(),
        allow_agent_writes: false,
        ..FactCloudPluginConfig::default()
    })
    .with_semantic_sieve(
        SemanticSieveHandle::new(select_llm.clone(), "flash-sieve", 5_000),
        false,
        true,
    );

    // First selection injects the fact once.
    let first = plugin_select
        .select_facts_for_context(
            &pctx,
            "investigating gateway timeout",
            &["gateway-timeout".to_owned()],
            3,
            900,
        )
        .await;
    assert!(first.as_deref().unwrap_or("").contains("Retry idempotency"));
    assert_eq!(select_llm.calls.load(Ordering::Acquire), 1);

    // Rephrased identical-vocabulary cue must skip the aux LLM completely.
    let rephrased = plugin_select
        .select_facts_for_context(
            &pctx,
            "investigating gateway timeout",
            &["timeout-gateway".to_owned()],
            3,
            900,
        )
        .await;
    assert!(rephrased.is_none());
    assert_eq!(select_llm.calls.load(Ordering::Acquire), 1);

    // Novel cue with no remaining un-injected candidates must also skip the aux LLM & never re-inject.
    let repeat_new_cue = plugin_select
        .select_facts_for_context(
            &pctx,
            "investigating proxy circuit",
            &["proxy-circuit".to_owned()],
            3,
            900,
        )
        .await;
    assert!(repeat_new_cue.is_none());
    assert_eq!(select_llm.calls.load(Ordering::Acquire), 1);

    // Write-side: append a technical bash_pty event + a housekeeping asset_write event.
    let tech_ev = EventEnvelope::new(
        None,
        pctx.agent_id.clone(),
        ExecutorKind::Native,
        EventPayload::ToolResult {
            call_id: ToolCallId::from("c1"),
            tool_name: "bash_pty".to_owned(),
            output: ToolOutput::ok("rpc returned empty revert data on staticcall"),
            duration_ms: 12,
        },
    );
    let tech_loc = format!("session:{}#event:{}", pctx.session_id, tech_ev.id);
    let tech_id = tech_ev.id.clone();
    pctx.event_log.append(tech_ev).await.unwrap();

    let meta_ev = EventEnvelope::new(
        Some(tech_id),
        pctx.agent_id.clone(),
        ExecutorKind::Native,
        EventPayload::ToolResult {
            call_id: ToolCallId::from("c2"),
            tool_name: "asset_write".to_owned(),
            output: ToolOutput::ok("stored note in global scope"),
            duration_ms: 5,
        },
    );
    let meta_head = meta_ev.id.clone();
    pctx.event_log.append(meta_ev).await.unwrap();

    // Sieve returns ONLY a harness-meta fact (about asset_write/HANDOFF.md), which must be
    // rejected; meanwhile Sieve DID return valid JSON, so legacy Pass 4 MUST NOT harvest the
    // `## Persisted state` or `## Custom heading` markdown sections from final_output!
    let curate_llm = Arc::new(CountingSieveLlm {
        reply: format!(
            r#"{{"facts":[{{"title":"Use global scope for asset_write","claim":"When project asset scope is unconfigured, call asset_write with global scope and write HANDOFF.md.","component":"harness","surface_hint":"m16","evidence_locator":"{tech_loc}"}}]}}"#
        ),
        calls: AtomicUsize::new(0),
    });
    let plugin_curate = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec!["engagement/dedup-test".to_owned()],
        write_vault: "engagement/dedup-test".to_owned(),
        allow_agent_writes: false,
        curator_mode: FactCuratorMode::Inline,
        curator_timeout_ms: 5_000,
        ..FactCloudPluginConfig::default()
    })
    .with_semantic_sieve(
        SemanticSieveHandle::new(curate_llm.clone(), "flash-sieve", 5_000),
        true,
        false,
    );

    let mut outcome = AgentRunOutcome {
        task_id: qioqio_core::TaskId::new(),
        agent_id: pctx.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        termination: qioqio_core::RunTermination::Completed,
        steps: 4,
        final_output: "## Persisted state\nSaved deployment map into M16 global scope for next epoch.\n\n## Custom raw heading\nLong enough descriptive paragraph that legacy Pass 4 would otherwise dump verbatim into the store.".to_owned(),
        usage: TokenUsage::default(),
        head_event_id: Some(meta_head),
        verified: false,
    };
    plugin_curate.after_agent(&pctx, &mut outcome).await.unwrap();
    assert_eq!(curate_llm.calls.load(Ordering::Acquire), 1);

    // Neither the rejected harness-meta fact nor legacy Pass 4 sections may be persisted.
    let all_facts = store
        .search(&FactQuery {
            query: String::new(),
            vaults: vec!["engagement/dedup-test".to_owned()],
            include_staged: true,
            limit: 20,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        all_facts.total_matched, 1,
        "only the original seeded fact should exist; got: {:?}",
        all_facts
            .verified_and_active
            .iter()
            .map(|h| &h.fact.title)
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn fact_get_resolves_short_id_prefix_and_sieve_caps_zero_fts_catalog_rescans() {
    use crate::semantic_sieve::SemanticSieveHandle;
    use crate::state_bridge::FactRecallProvider;
    use qioqio_core::{FinishReason, LlmProvider, LlmRequest, LlmResponse, TokenUsage};
    use qioqio_facts::{
        EvidenceKind, FactKind, FactStore, LifecycleState, NewEvidenceInput, NewFactInput,
        OriginRef, ScopeSpec, VerificationStatus, Visibility,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct EmptySieveLlm {
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl LlmProvider for EmptySieveLlm {
        fn provider_id(&self) -> &str {
            "empty-sieve"
        }
        async fn complete(&self, req: LlmRequest) -> qioqio_core::CoreResult<LlmResponse> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            Ok(LlmResponse {
                model: req.model,
                content: r#"{"selected_ids":[]}"#.to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let facts_dir = dir.path().join("facts");
    let work_dir = dir.path().join("ws");
    std::fs::create_dir_all(&work_dir).unwrap();

    let store = FactStore::open_dir(&facts_dir).unwrap();
    let seeded = store
        .record_fact(NewFactInput {
            vault: "engagement/prefix-test".to_owned(),
            visibility: Visibility::Private,
            kind: FactKind::Mechanism,
            title: "Quartz scheduler misfire threshold".to_owned(),
            claim: "Quartz marks jobs as misfired when fire time lags beyond misfireThreshold milliseconds.".to_owned(),
            excerpt: None,
            surface: "runtime://quartz_misfire".to_owned(),
            dimension: Default::default(),
            sub_anchors: Vec::new(),
            scope: ScopeSpec {
                subject: "scheduler".to_owned(),
                component: "quartz".to_owned(),
                ..Default::default()
            },
            testability: Default::default(),
            requested_status: Some(VerificationStatus::Observed),
            lifecycle: Some(LifecycleState::Active),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: Default::default(),
            wait_condition: None,
            skill_refs: Vec::new(),
            tags: Vec::new(),
            origin: OriginRef::default(),
            evidence: vec![NewEvidenceInput {
                relation: Default::default(),
                evidence_kind: EvidenceKind::RuntimeTrace,
                locator: "session:prev#event:42".to_owned(),
                content_sha256: None,
                summary: "quartz trace".to_owned(),
                upstream_lineage_key: None,
                ext: Default::default(),
            }],
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: Default::default(),
        })
        .unwrap();

    // 1. Short 8-char prefix resolves full detail + evidence cleanly via store & FactGetTool.
    let short_prefix: String = seeded.0.id.chars().take(8).collect();
    let detail = store.get_detail(&short_prefix, true, true).unwrap();
    assert_eq!(detail.fact.id, seeded.0.id);
    assert_eq!(detail.evidence.len(), 1);
    assert_eq!(detail.evidence[0].locator, "session:prev#event:42");

    // 2. Repeated zero-FTS5 cue batches cap full-catalog Sieve rescans at 2, while an FTS5 hit
    //    ("quartz") still triggers Sieve immediately!
    let llm = Arc::new(EmptySieveLlm {
        calls: AtomicUsize::new(0),
    });
    let pctx = test_plugin_ctx(&work_dir);
    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir,
        read_vaults: vec!["engagement/prefix-test".to_owned()],
        write_vault: "engagement/prefix-test".to_owned(),
        allow_agent_writes: false,
        ..FactCloudPluginConfig::default()
    })
    .with_semantic_sieve(
        SemanticSieveHandle::new(llm.clone(), "flash-sieve", 5_000),
        false,
        true,
    );

    // Three distinct zero-FTS5 cue batches -> only first 2 invoke aux LLM.
    for cue in ["alpha-unrelated", "beta-unrelated", "gamma-unrelated"] {
        let _ = plugin
            .select_facts_for_context(&pctx, "context", &[cue.to_owned()], 3, 900)
            .await;
    }
    assert_eq!(
        llm.calls.load(Ordering::Acquire),
        2,
        "zero-FTS5 full-catalog rescans must be capped at 2 per session"
    );

    // An actual FTS5-matching cue ("quartz") bypasses the zero-FTS5 cap and invokes Sieve.
    let _ = plugin
        .select_facts_for_context(&pctx, "context", &["quartz".to_owned()], 3, 900)
        .await;
    assert_eq!(
        llm.calls.load(Ordering::Acquire),
        3,
        "FTS5-matched cue must still reach SemanticSieve"
    );
}

#[test]
fn recall_returns_untruncated_claims_and_honors_configured_max_recall_items() {
    use crate::state_bridge::FactRecallProvider;
    use qioqio_facts::*;

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let facts_dir = tmp.path().join("facts");
    let store = FactStore::open_dir(&facts_dir).unwrap();

    let long_tail = "END_SENTINEL_MUST_NOT_BE_TRUNCATED_BY_CHAR_CAP";
    for idx in 1..=6 {
        let claim = format!(
            "Detailed reusable mechanism #{idx} explaining multi-layer component behavior in full detail: {} {long_tail}",
            "clause ".repeat(60),
        );
        store
            .record_fact(NewFactInput {
                vault: "global".to_owned(),
                visibility: Visibility::Shareable,
                kind: FactKind::Mechanism,
                title: format!(
                    "Detailed long title #{idx} for widget-engine runtime boundary verification"
                ),
                claim,
                excerpt: None,
                surface: format!("widget-engine::surface_{idx}"),
                dimension: AnalysisAspect::ComputationAndTransform,
                sub_anchors: vec![],
                scope: ScopeSpec {
                    subject: "widget-engine".to_owned(),
                    component: "widget-engine".to_owned(),
                    ..Default::default()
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
                tags: vec!["widget-engine".to_owned()],
                origin: OriginRef::human("tester"),
                evidence: vec![],
                host_verified_evidence: true,
                source_bundle_id: None,
                ext: BTreeMap::new(),
            })
            .unwrap();
    }

    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir,
        read_vaults: vec!["global".to_owned()],
        write_vault: "global".to_owned(),
        inject_session_hint: true,
        max_hint_chars: 1200,
        max_recall_items: 6,
        allow_agent_writes: false,
        ..FactCloudPluginConfig::default()
    });
    assert_eq!(plugin.default_recall_limit(), 6);

    let pctx = test_plugin_ctx(&ws);
    let recalled = plugin
        .recall_compact(&pctx, &["widget-engine/1.0".to_owned()], 0, 200)
        .expect("recall must return all 6 matching facts");
    assert_eq!(
        recalled.lines().count(),
        6,
        "must honor configured max_recall_items=6 without legacy 5-item cap"
    );
    assert_eq!(
        recalled.matches(long_tail).count(),
        6,
        "every recalled fact must preserve its complete untruncated claim tail"
    );
    assert!(
        recalled.len() > 2500,
        "recall output must not be truncated by legacy 900/1200 char caps (got {} chars)",
        recalled.len()
    );
}

#[tokio::test]
async fn pre_compact_unlocks_pruned_facts_and_keeps_retained_facts_deduped() {
    use super::PLUGIN_ID;
    use crate::state_bridge::FactRecallProvider;
    use qioqio_core::{ChatMessage, CompactContext};
    use qioqio_facts::*;

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let facts_dir = tmp.path().join("facts");
    let store = FactStore::open_dir(&facts_dir).unwrap();

    let (pruned_fact, _) = store
        .record_fact(NewFactInput {
            vault: "global".to_owned(),
            visibility: Visibility::Shareable,
            kind: FactKind::Mechanism,
            title: "Alpha pruned mechanism".to_owned(),
            claim: "Alpha engine detail that gets pruned on compaction.".to_owned(),
            excerpt: None,
            surface: "alpha-srv::pruned".to_owned(),
            dimension: AnalysisAspect::ComputationAndTransform,
            sub_anchors: vec![],
            scope: ScopeSpec {
                subject: "alpha-srv".to_owned(),
                component: "alpha-srv".to_owned(),
                ..Default::default()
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
            tags: vec!["alpha-srv".to_owned()],
            origin: OriginRef::human("tester"),
            evidence: vec![],
            host_verified_evidence: true,
            source_bundle_id: None,
            ext: BTreeMap::new(),
        })
        .unwrap();

    let (kept_fact, _) = store
        .record_fact(NewFactInput {
            vault: "global".to_owned(),
            visibility: Visibility::Shareable,
            kind: FactKind::Mechanism,
            title: "Beta kept mechanism".to_owned(),
            claim: "Beta engine detail that stays in kept tail.".to_owned(),
            excerpt: None,
            surface: "beta-srv::kept".to_owned(),
            dimension: AnalysisAspect::ComputationAndTransform,
            sub_anchors: vec![],
            scope: ScopeSpec {
                subject: "beta-srv".to_owned(),
                component: "beta-srv".to_owned(),
                ..Default::default()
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
            tags: vec!["beta-srv".to_owned()],
            origin: OriginRef::human("tester"),
            evidence: vec![],
            host_verified_evidence: true,
            source_bundle_id: None,
            ext: BTreeMap::new(),
        })
        .unwrap();

    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir,
        read_vaults: vec!["global".to_owned()],
        write_vault: "global".to_owned(),
        inject_session_hint: true,
        max_recall_items: 5,
        allow_agent_writes: false,
        ..FactCloudPluginConfig::default()
    });
    let pctx = test_plugin_ctx(&ws);

    // 1. Recall both facts so both are recorded in `injected_fact_ids`.
    let alpha_recall = plugin
        .recall_compact(&pctx, &["alpha-srv/1.0".to_owned()], 3, usize::MAX)
        .expect("alpha fact should recall");
    let _beta_recall = plugin
        .recall_compact(&pctx, &["beta-srv/1.0".to_owned()], 3, usize::MAX)
        .expect("beta fact should recall");
    assert!(
        plugin
            .recall_compact(&pctx, &["alpha-srv/1.0".to_owned()], 3, usize::MAX)
            .is_none(),
        "alpha should be deduped before compaction"
    );
    assert!(
        plugin
            .recall_compact(&pctx, &["beta-srv/1.0".to_owned()], 3, usize::MAX)
            .is_none(),
        "beta should be deduped before compaction"
    );

    // 2. Simulate compaction where ONLY alpha's recall message is in the pruned prefix
    //    (`compact_ctx.messages`), while beta's recall message survives in the retained tail.
    let mut compact_ctx = CompactContext {
        pinned_constraints: Vec::new(),
        messages: vec![
            ChatMessage::user("initial probe"),
            ChatMessage::plugin_context(
                PLUGIN_ID,
                format!("[FactCloud M15 Recall] Matched observed cues [alpha-srv/1.0]:\n{alpha_recall}"),
            ),
        ],
        target_token_budget: 2000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: false,
    };
    plugin.pre_compact(&pctx, &mut compact_ctx).await.unwrap();

    // 3. Pruned alpha fact is unlocked for recall; retained beta fact stays deduped.
    let alpha_again = plugin
        .recall_compact(&pctx, &["alpha-srv/1.0".to_owned()], 3, usize::MAX)
        .expect("pruned alpha fact must be unlocked after pre_compact");
    let short_alpha: String = pruned_fact.id.chars().take(8).collect();
    assert!(alpha_again.contains(&short_alpha));
    assert!(
        plugin
            .recall_compact(&pctx, &["beta-srv/1.0".to_owned()], 3, usize::MAX)
            .is_none(),
        "retained beta fact {} must stay deduped after pre_compact",
        kept_fact.id
    );

    // 4. pre_compact must NOT re-arm Turn-1 catalog hint.
    let mut msgs = vec![ChatMessage::user("continue")];
    let mut mask = None;
    let mut mctx = qioqio_core::ModelHookContext {
        step: 10,
        static_system_prefix: "",
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "planner",
    };
    plugin.before_model(&pctx, &mut mctx).await.unwrap();
    assert!(
        !msgs
            .iter()
            .any(|m| m.content.contains("[FactCloud M15 Catalog]")),
        "pre_compact must not re-arm Turn-1 catalog summary"
    );
}

#[tokio::test]
async fn pre_compact_clears_evaluated_cue_tokens_and_zero_fts_scans() {
    use crate::semantic_sieve::SemanticSieveHandle;
    use crate::state_bridge::FactRecallProvider;
    use qioqio_core::{ChatMessage, CompactContext, FinishReason, LlmProvider, LlmRequest, LlmResponse, TokenUsage};
    use qioqio_facts::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingEmptySieveLlm {
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl LlmProvider for CountingEmptySieveLlm {
        fn provider_id(&self) -> &str {
            "counting-empty-sieve"
        }

        async fn complete(&self, req: LlmRequest) -> qioqio_core::CoreResult<LlmResponse> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            Ok(LlmResponse {
                model: req.model,
                content: r#"{"selected_ids":[]}"#.to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let facts_dir = tmp.path().join("facts");
    let store = FactStore::open_dir(&facts_dir).unwrap();
    store
        .record_fact(NewFactInput {
            vault: "global".to_owned(),
            visibility: Visibility::Shareable,
            kind: FactKind::Mechanism,
            title: "Quartz scheduler nuance".to_owned(),
            claim: "Quartz cron jobs serialize state into job data maps.".to_owned(),
            excerpt: None,
            surface: "quartz::scheduler".to_owned(),
            dimension: AnalysisAspect::ComputationAndTransform,
            sub_anchors: vec![],
            scope: ScopeSpec {
                subject: "quartz".to_owned(),
                component: "quartz".to_owned(),
                ..Default::default()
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
            tags: vec!["quartz".to_owned()],
            origin: OriginRef::human("tester"),
            evidence: vec![],
            host_verified_evidence: true,
            source_bundle_id: None,
            ext: BTreeMap::new(),
        })
        .unwrap();

    let llm = Arc::new(CountingEmptySieveLlm {
        calls: AtomicUsize::new(0),
    });
    let plugin = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir,
        read_vaults: vec!["global".to_owned()],
        write_vault: "global".to_owned(),
        allow_agent_writes: false,
        ..FactCloudPluginConfig::default()
    })
    .with_semantic_sieve(
        SemanticSieveHandle::new(llm.clone(), "flash-sieve", 5_000),
        false,
        true,
    );
    let pctx = test_plugin_ctx(&ws);

    // Exhaust zero-FTS5 scans (cap = 2) and evaluate "quartz" cue once.
    for cue in ["alpha-miss", "beta-miss", "gamma-miss"] {
        let _ = plugin
            .select_facts_for_context(&pctx, "context", &[cue.to_owned()], 3, usize::MAX)
            .await;
    }
    assert_eq!(llm.calls.load(Ordering::Acquire), 2);
    let _ = plugin
        .select_facts_for_context(&pctx, "context", &["quartz".to_owned()], 3, usize::MAX)
        .await;
    assert_eq!(llm.calls.load(Ordering::Acquire), 3);
    // Repeated same-vocabulary cue is suppressed before compaction.
    let _ = plugin
        .select_facts_for_context(&pctx, "context", &["quartz".to_owned()], 3, usize::MAX)
        .await;
    assert_eq!(llm.calls.load(Ordering::Acquire), 3);

    // Trigger pre_compact -> clears evaluated_cue_tokens and sieve_zero_fts_scans.
    let mut compact_ctx = CompactContext {
        pinned_constraints: Vec::new(),
        messages: vec![ChatMessage::user("old turn")],
        target_token_budget: 2000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: false,
    };
    plugin.pre_compact(&pctx, &mut compact_ctx).await.unwrap();

    // Both same-vocabulary cue and zero-FTS5 cue can evaluate through SemanticSieve again.
    let _ = plugin
        .select_facts_for_context(&pctx, "context", &["quartz".to_owned()], 3, usize::MAX)
        .await;
    assert_eq!(
        llm.calls.load(Ordering::Acquire),
        4,
        "same cue vocabulary must re-evaluate via SemanticSieve after pre_compact"
    );
    let _ = plugin
        .select_facts_for_context(&pctx, "context", &["delta-miss".to_owned()], 3, usize::MAX)
        .await;
    assert_eq!(
        llm.calls.load(Ordering::Acquire),
        5,
        "zero-FTS5 catalog scan budget must reset after pre_compact"
    );
}
