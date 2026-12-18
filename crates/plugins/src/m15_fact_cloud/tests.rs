use std::collections::BTreeMap;
use std::sync::Arc;

use qioqio_core::{
    AgentId, AgentStartContext, BudgetLimits, DefaultSessionState, EventLog, ExecutorKind,
    HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, PluginContext, SessionId,
    ToolContext,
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

    // Cold-start before_agent hint
    let pctx = test_plugin_ctx(&ws);
    let mut start = AgentStartContext {
        static_system_prefix: "System prompt.".to_owned(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start).await.unwrap();
    assert!(start.static_system_prefix.contains("[FactCloud M15]"));
    assert!(start.static_system_prefix.contains("1 active"));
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
