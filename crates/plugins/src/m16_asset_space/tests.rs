use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use qioqio_assets::{AssetScope, AssetSpacePaths, AssetStore};
use qioqio_core::{
    AgentId, AgentStartContext, BudgetLimits, DefaultSessionState, EventLog, ExecutorKind,
    HarnessPlugin, InMemoryBlackboardStore, InMemoryEventLog, PluginContext, SessionId,
    ToolContext,
};
use qioqio_facts::FactStore;
use serde_json::{Value, json};

use super::{AssetSpaceConfig, AssetSpacePlugin};
use crate::m10_safety_guard::Redactor;

fn tool_ctx(ws: &Path, env_pairs: &[(&str, &str)]) -> ToolContext {
    let mut ctx =
        ToolContext::new(SessionId::new(), AgentId::from_string("agent-1"), ws.to_path_buf());
    for (k, v) in env_pairs {
        ctx.env.insert((*k).to_owned(), (*v).to_owned());
    }
    ctx
}

fn plugin_ctx(ws: &Path) -> PluginContext {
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

#[test]
fn m16_mounts_two_tools_only_with_valid_json_schemas() {
    let plugin = AssetSpacePlugin::new(AssetSpaceConfig::default());
    let tools = plugin.tools();
    assert_eq!(tools.len(), 2);

    let names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
    assert_eq!(names, vec!["asset_write", "asset_search"]);

    let search_tool = tools.iter().find(|t| t.spec().name == "asset_search").unwrap();
    assert!(search_tool.spec().read_only);
    assert!(search_tool.is_concurrency_safe());

    for tool in &tools {
        let spec = tool.spec();
        assert_eq!(spec.parameters_schema.get("type"), Some(&json!("object")));
        assert!(
            spec.parameters_schema
                .get("properties")
                .and_then(Value::as_object)
                .is_some()
        );
        assert!(!spec.parameters_schema.contains_key("title"));
    }

    let ro_plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        allow_agent_writes: false,
        ..AssetSpaceConfig::default()
    });
    assert_eq!(ro_plugin.tools().len(), 1);
    assert_eq!(ro_plugin.tools()[0].spec().name, "asset_search");
}

#[tokio::test]
async fn m16_dynamic_per_call_ctx_env_isolates_concurrent_subagents() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();

    let leader_session = tmp.path().join("leader_assets");
    let chal_a_session = tmp.path().join("chal_a_assets");
    let chal_b_session = tmp.path().join("chal_b_assets");
    let global_dir = tmp.path().join("global_assets");
    let project_dir = tmp.path().join("project_assets");

    let plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        global_dir: Some(global_dir),
        project_dir: Some(project_dir),
        session_dir: Some(leader_session.clone()),
        ..AssetSpaceConfig::default()
    });

    let tools = plugin.tools();
    let write_tool = tools.iter().find(|t| t.spec().name == "asset_write").unwrap();
    let search_tool = tools.iter().find(|t| t.spec().name == "asset_search").unwrap();

    let ctx_a = tool_ctx(
        &ws,
        &[("QIOQIO_ASSET_SESSION_DIR", chal_a_session.to_str().unwrap())],
    );
    let ctx_b = tool_ctx(
        &ws,
        &[("QIOQIO_ASSET_SESSION_DIR", chal_b_session.to_str().unwrap())],
    );
    let ctx_leader = tool_ctx(&ws, &[]);

    let out_a = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "Alpha Endpoint Discovery",
                "content": "Alpha-only session payload"
            }),
            &ctx_a,
        )
        .await
        .unwrap();
    assert!(!out_a.is_error, "write A failed: {}", out_a.content);

    let out_b = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "Beta Config Note",
                "content": "Beta-only session payload"
            }),
            &ctx_b,
        )
        .await
        .unwrap();
    assert!(!out_b.is_error, "write B failed: {}", out_b.content);

    // Subagent A sees only Alpha, never Beta.
    let res_a: Value = serde_json::from_str(
        &search_tool
            .execute(json!({"mode": "query", "scope": "session"}), &ctx_a)
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert_eq!(res_a["count"], 1);
    assert_eq!(res_a["results"][0]["title"], "Alpha Endpoint Discovery");

    // Subagent B sees only Beta, never Alpha.
    let res_b: Value = serde_json::from_str(
        &search_tool
            .execute(json!({"mode": "query", "scope": "session"}), &ctx_b)
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert_eq!(res_b["count"], 1);
    assert_eq!(res_b["results"][0]["title"], "Beta Config Note");

    // Leader session directory was not polluted by either subagent.
    assert!(!AssetSpacePaths::db_path(&leader_session).exists());
    let res_leader: Value = serde_json::from_str(
        &search_tool
            .execute(json!({"mode": "query", "scope": "session"}), &ctx_leader)
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert_eq!(res_leader["count"], 0);
}

#[tokio::test]
async fn m16_progressive_disclosure_bounds_large_inline_and_blob_payloads() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let sess_dir = tmp.path().join("sess_assets");
    let global_dir = tmp.path().join("global_assets");

    let large_file = ws.join("large_dump.bin");
    let payload = vec![b'A'; 256 * 1024];
    std::fs::write(&large_file, &payload).unwrap();

    let plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        global_dir: Some(global_dir),
        session_dir: Some(sess_dir),
        ..AssetSpaceConfig::default()
    });
    let tools = plugin.tools();
    let write_tool = tools.iter().find(|t| t.spec().name == "asset_write").unwrap();
    let search_tool = tools.iter().find(|t| t.spec().name == "asset_search").unwrap();
    let ctx = tool_ctx(&ws, &[]);

    // 1. Large managed blob file stays on disk; search returns local_path, not raw bytes.
    let blob_put = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "file",
                "title": "Large Artifact Blob",
                "summary": "256 KiB payload stored on disk",
                "source_path": large_file.to_str().unwrap(),
                "copy_blob": true
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!blob_put.is_error, "blob put failed: {}", blob_put.content);
    let blob_json: Value = serde_json::from_str(&blob_put.content).unwrap();
    let blob_id = blob_json["asset_id"].as_str().unwrap();
    assert_eq!(blob_json["size_bytes"], 256 * 1024);
    assert!(blob_json["local_path"].as_str().is_some());
    assert!(blob_json["inline_preview"].is_null());

    // 2. Large inline text (> 2048 chars) is truncated to <= 2048 chars in query & get.
    let long_text = "X".repeat(10_000);
    let inline_put = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "snippet",
                "title": "Long Trace Snippet",
                "content": long_text
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!inline_put.is_error);
    let inline_json: Value = serde_json::from_str(&inline_put.content).unwrap();
    let inline_id = inline_json["asset_id"].as_str().unwrap();

    let got_inline: Value = serde_json::from_str(
        &search_tool
            .execute(json!({"mode": "get", "asset_id": inline_id}), &ctx)
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    let preview = got_inline["inline_preview"].as_str().unwrap();
    assert_eq!(preview.chars().count(), 2048);
    assert_eq!(got_inline["inline_truncated"], true);

    let got_blob: Value = serde_json::from_str(
        &search_tool
            .execute(json!({"mode": "get", "asset_id": blob_id}), &ctx)
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    let local_path = got_blob["local_path"].as_str().unwrap();
    assert!(Path::new(local_path).is_file());
}

#[tokio::test]
async fn m16_secret_promotion_rejected_before_touching_target_or_fact_cloud() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let sess_dir = tmp.path().join("sess");
    let proj_dir = tmp.path().join("proj");
    let glob_dir = tmp.path().join("glob");
    let facts_dir = tmp.path().join("facts");

    let plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        global_dir: Some(glob_dir.clone()),
        project_dir: Some(proj_dir.clone()),
        session_dir: Some(sess_dir.clone()),
        facts_dir: Some(facts_dir.clone()),
        ..AssetSpaceConfig::default()
    })
    .with_redactor(Arc::new(Redactor::new(&["sk-secret-token-value".to_owned()])));

    let tools = plugin.tools();
    let write_tool = tools.iter().find(|t| t.spec().name == "asset_write").unwrap();
    let ctx = tool_ctx(&ws, &[]);

    // Secret cannot be created directly in project or global.
    let bad_proj = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "project",
                "kind": "note",
                "title": "Blocked secret",
                "content": "secret",
                "sensitivity": "secret"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(bad_proj.is_error);
    assert!(!AssetSpacePaths::db_path(&proj_dir).exists());

    // Secret CAN be stored in session.
    let sec_put = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "Ephemeral session credential",
                "content": "Bearer tok_ephemeral_12345",
                "sensitivity": "secret"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!sec_put.is_error, "secret session put failed: {}", sec_put.content);
    let sec_id = serde_json::from_str::<Value>(&sec_put.content).unwrap()["asset_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Promoting secret to project, global, or fact_cloud MUST fail before touching target DBs.
    for target in ["project", "global", "fact_cloud"] {
        let res = write_tool
            .execute(
                json!({
                    "action": "promote",
                    "scope": "session",
                    "asset_id": sec_id,
                    "target_scope": target
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(res.is_error, "secret promote to {target} MUST fail");
        assert!(
            res.content.contains("strictly forbidden"),
            "unexpected error for {target}: {}",
            res.content
        );
    }
    assert!(!AssetSpacePaths::db_path(&proj_dir).exists());
    assert!(!AssetSpacePaths::db_path(&glob_dir).exists());
    assert!(!facts_dir.join("facts.db").exists());

    // Normal asset promotes cleanly (with M10 redaction) to project, global, and fact_cloud.
    let norm_put = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "document",
                "title": "Service interface spec",
                "summary": "Spec documented with placeholder sk-secret-token-value",
                "content": "Endpoint GET /v1/health returns 200 OK.",
                "tags": ["api", "health"]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!norm_put.is_error);
    let norm_json: Value = serde_json::from_str(&norm_put.content).unwrap();
    assert!(!norm_json["summary"].as_str().unwrap().contains("sk-secret-token-value"));
    let norm_id = norm_json["asset_id"].as_str().unwrap();

    let prom_proj = write_tool
        .execute(
            json!({
                "action": "promote",
                "scope": "session",
                "asset_id": norm_id,
                "target_scope": "project"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!prom_proj.is_error, "promote to project failed: {}", prom_proj.content);
    let proj_store = AssetStore::open(&proj_dir, AssetScope::Project).unwrap();
    assert_eq!(proj_store.list(None, None, 10).unwrap().len(), 1);

    let prom_glob = write_tool
        .execute(
            json!({
                "action": "promote",
                "scope": "session",
                "asset_id": norm_id,
                "target_scope": "global"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!prom_glob.is_error, "promote to global failed: {}", prom_glob.content);
    let glob_store = AssetStore::open(&glob_dir, AssetScope::Global).unwrap();
    assert_eq!(glob_store.list(None, None, 10).unwrap().len(), 1);

    let prom_fc = write_tool
        .execute(
            json!({
                "action": "promote",
                "scope": "session",
                "asset_id": norm_id,
                "target_scope": "fact_cloud"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!prom_fc.is_error, "promote to fact_cloud failed: {}", prom_fc.content);
    let fc_store = FactStore::open_dir(&facts_dir).unwrap();
    assert_eq!(fc_store.stats(None).unwrap().total_facts, 1);
}

#[tokio::test]
async fn m16_link_matrix_and_untrusted_repo_and_prefix_stability() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let sess_dir = tmp.path().join("sess");

    let plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        global_dir: Some(tmp.path().join("glob")),
        session_dir: Some(sess_dir),
        ..AssetSpaceConfig::default()
    });
    let tools = plugin.tools();
    let write_tool = tools.iter().find(|t| t.spec().name == "asset_write").unwrap();
    let search_tool = tools.iter().find(|t| t.spec().name == "asset_search").unwrap();
    let ctx = tool_ctx(&ws, &[]);

    let a1: Value = serde_json::from_str(
        &write_tool
            .execute(
                json!({"action": "put", "kind": "entity", "title": "Gateway", "content": "gw"}),
                &ctx,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    let a2: Value = serde_json::from_str(
        &write_tool
            .execute(
                json!({"action": "put", "kind": "document", "title": "Schema", "content": "doc"}),
                &ctx,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    let a3: Value = serde_json::from_str(
        &write_tool
            .execute(
                json!({"action": "put", "kind": "document", "title": "Runbook", "content": "rb"}),
                &ctx,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();

    let id1 = a1["asset_id"].as_str().unwrap();
    let id2 = a2["asset_id"].as_str().unwrap();
    let _id3 = a3["asset_id"].as_str().unwrap();

    let link_out = write_tool
        .execute(
            json!({
                "action": "link",
                "scope": "session",
                "src_id": id1,
                "rel": "documented_by",
                "dst_id": id2,
                "link_state": "verified",
                "note": "Checked schema parity"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!link_out.is_error, "link failed: {}", link_out.content);

    let matrix: Value = serde_json::from_str(
        &search_tool
            .execute(
                json!({
                    "mode": "matrix",
                    "scope": "session",
                    "src_kind": "entity",
                    "dst_kind": "document",
                    "rel": "documented_by",
                    "include_unlinked_pairs": true
                }),
                &ctx,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert_eq!(matrix["summary"]["verified"], 1);
    assert_eq!(matrix["rows"].as_array().unwrap().len(), 1);
    assert_eq!(matrix["missing_pairs"].as_array().unwrap().len(), 1);

    // Static prefix stays byte-identical before and after asset writes.
    let pctx = plugin_ctx(&ws);
    let mut s1 = AgentStartContext {
        static_system_prefix: "Base".to_owned(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    let mut s2 = s1.clone();
    plugin.before_agent(&pctx, &mut s1).await.unwrap();
    plugin.before_agent(&pctx, &mut s2).await.unwrap();
    assert_eq!(s1.static_system_prefix, s2.static_system_prefix);
    assert!(s1.static_system_prefix.contains("[AssetSpace M16]"));

    // Untrusted repo blocks workspace-nested stores.
    let untrusted_plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        untrusted_repo: true,
        global_dir: Some(ws.join(".qioqio/global_assets")),
        project_dir: Some(ws.join(".qioqio/assets")),
        session_dir: Some(ws.join(".qioqio/sess_assets")),
        ..AssetSpaceConfig::default()
    });
    let ut_search = untrusted_plugin
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "asset_search")
        .unwrap();
    let ut_res = ut_search
        .execute(json!({"mode": "query", "scope": "project"}), &ctx)
        .await
        .unwrap();
    assert!(ut_res.is_error);
    assert!(ut_res.content.contains("untrusted workspace"));
}

#[tokio::test]
async fn asset_write_update_forbids_downgrading_secret_to_normal() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        global_dir: Some(tmp.path().join("global")),
        project_dir: Some(tmp.path().join("project")),
        session_dir: Some(tmp.path().join("session")),
        ..AssetSpaceConfig::default()
    });
    let write_tool = plugin
        .tools()
        .into_iter()
        .find(|t| t.spec().name == "asset_write")
        .unwrap();
    let ctx = tool_ctx(&ws, &[]);

    let created_out = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "raw-credential",
                "content": "Bearer eyJsecret.payload.sig",
                "sensitivity": "secret"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!created_out.is_error, "put failed: {}", created_out.content);
    let created: Value = serde_json::from_str(&created_out.content).unwrap();
    let asset_id = created["asset_id"].as_str().unwrap().to_owned();

    // Attempting to downgrade sensitivity from secret -> normal must fail.
    let downgrade_out = write_tool
        .execute(
            json!({
                "action": "update",
                "scope": "session",
                "asset_id": asset_id,
                "sensitivity": "normal"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(downgrade_out.is_error);
    assert!(
        downgrade_out.content.contains("strictly forbidden"),
        "unexpected message: {}",
        downgrade_out.content
    );

    // Subsequent promotion must still be blocked.
    let promote_out = write_tool
        .execute(
            json!({
                "action": "promote",
                "scope": "session",
                "target_scope": "project",
                "asset_id": asset_id
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(promote_out.is_error);
    assert!(promote_out.content.contains("forbidden"));
}

#[tokio::test]
async fn asset_search_graph_and_path_modes_traverse_multihop_links() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        global_dir: Some(tmp.path().join("global")),
        project_dir: Some(tmp.path().join("project")),
        session_dir: Some(tmp.path().join("session")),
        ..AssetSpaceConfig::default()
    });
    let tools = plugin.tools();
    let write_tool = tools.iter().find(|t| t.spec().name == "asset_write").unwrap();
    let search_tool = tools
        .iter()
        .find(|t| t.spec().name == "asset_search")
        .unwrap();
    let ctx = tool_ctx(&ws, &[]);

    let mut ids = Vec::new();
    for title in ["Gateway", "App Tier", "Data Vault"] {
        let out = write_tool
            .execute(
                json!({
                    "action": "put",
                    "scope": "session",
                    "kind": "entity",
                    "title": title,
                    "content": title
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "put failed: {}", out.content);
        let parsed: Value = serde_json::from_str(&out.content).unwrap();
        ids.push(parsed["asset_id"].as_str().unwrap().to_owned());
    }

    for (src, dst, rel, state) in [
        (&ids[0], &ids[1], "forwards_to", "verified"),
        (&ids[1], &ids[2], "queries", "discovered"),
        (&ids[0], &ids[2], "direct_blocked", "failed"),
    ] {
        let out = write_tool
            .execute(
                json!({
                    "action": "link",
                    "scope": "session",
                    "src_id": src,
                    "dst_id": dst,
                    "rel": rel,
                    "link_state": state
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "link failed: {}", out.content);
    }

    let graph_out = search_tool
        .execute(
            json!({
                "mode": "graph",
                "scope": "session",
                "asset_id": ids[0],
                "direction": "outbound",
                "max_depth": 3,
                "exclude_states": ["failed"]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!graph_out.is_error, "graph failed: {}", graph_out.content);
    let graph_json: Value = serde_json::from_str(&graph_out.content).unwrap();
    assert_eq!(graph_json["nodes"].as_array().unwrap().len(), 3);
    assert_eq!(graph_json["edges"].as_array().unwrap().len(), 2);
    assert_eq!(graph_json["topology_lines"].as_array().unwrap().len(), 2);

    let path_out = search_tool
        .execute(
            json!({
                "mode": "path",
                "scope": "session",
                "asset_id": ids[0],
                "dst_id": ids[2],
                "exclude_states": ["failed"]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!path_out.is_error, "path failed: {}", path_out.content);
    let path_json: Value = serde_json::from_str(&path_out.content).unwrap();
    assert_eq!(path_json["found"], true);
    assert_eq!(path_json["hop_count"], 2);
    let chain = path_json["path_chain"].as_str().unwrap();
    assert!(chain.contains("Gateway --(forwards_to:verified)--> App Tier"));
    assert!(chain.contains("--(queries:discovered)--> Data Vault"));

    // Inbound path must render reverse arrow `<--(rel:state)--`, never inverted `-->`.
    let rev_out = search_tool
        .execute(
            json!({
                "mode": "path",
                "scope": "session",
                "asset_id": ids[2],
                "dst_id": ids[0],
                "direction": "inbound",
                "exclude_states": ["failed"]
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!rev_out.is_error, "inbound path failed: {}", rev_out.content);
    let rev_json: Value = serde_json::from_str(&rev_out.content).unwrap();
    assert_eq!(rev_json["found"], true);
    let rev_chain = rev_json["path_chain"].as_str().unwrap();
    assert!(
        rev_chain.contains("Data Vault <--(queries:discovered)-- App Tier <--(forwards_to:verified)-- Gateway"),
        "expected reverse arrows in inbound path_chain, got: {rev_chain}"
    );

    // Unlink removes an individual edge cleanly.
    let links_out = search_tool
        .execute(
            json!({"mode": "links", "scope": "session", "asset_id": ids[0]}),
            &ctx,
        )
        .await
        .unwrap();
    let links_json: Value = serde_json::from_str(&links_out.content).unwrap();
    let first_link_id = links_json["links"][0]["id"].as_str().unwrap().to_owned();
    let unlink_out = write_tool
        .execute(
            json!({"action": "unlink", "scope": "session", "link_id": first_link_id}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!unlink_out.is_error, "unlink failed: {}", unlink_out.content);
}

#[tokio::test]
async fn m16_redacts_normal_inline_and_attrs_but_preserves_secret_session_assets() {
    use super::tools::{AssetSearchTool, AssetWriteTool};
    use qioqio_core::Tool as _;

    let tmp = tempfile::tempdir().unwrap();
    let secret_lit = "SUPER_SECRET_TOKEN_XYZ_987654".to_owned();
    let cfg = AssetSpaceConfig {
        session_dir: Some(tmp.path().join("sess")),
        ..Default::default()
    };
    let plugin = AssetSpacePlugin::new(cfg)
        .with_redactor(Arc::new(Redactor::new(std::slice::from_ref(&secret_lit))));
    let shared = plugin.shared_handle();
    let write_tool = AssetWriteTool::new(shared.clone());
    let search_tool = AssetSearchTool::new(shared);
    let ctx = tool_ctx(tmp.path(), &[]);

    // Normal put redacts inline content and attrs strings.
    let norm_out = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "Public Note",
                "content": format!("body has {secret_lit}"),
                "attrs": {"token": secret_lit, "nested": [secret_lit]}
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!norm_out.is_error, "normal put failed: {}", norm_out.content);
    let norm_id = serde_json::from_str::<Value>(&norm_out.content).unwrap()["asset_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let norm_get = search_tool
        .execute(json!({"mode": "get", "scope": "session", "asset_id": norm_id}), &ctx)
        .await
        .unwrap();
    assert!(
        !norm_get.content.contains(&secret_lit),
        "normal asset content/attrs must be redacted: {}",
        norm_get.content
    );

    // Secret put stays verbatim inside isolated session scope.
    let sec_out = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "Session Cred",
                "content": format!("raw={secret_lit}"),
                "sensitivity": "secret"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!sec_out.is_error);
    let sec_id = serde_json::from_str::<Value>(&sec_out.content).unwrap()["asset_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sec_get = search_tool
        .execute(json!({"mode": "get", "scope": "session", "asset_id": sec_id}), &ctx)
        .await
        .unwrap();
    assert!(sec_get.content.contains(&secret_lit));
}

#[tokio::test]
async fn untrusted_repo_fresh_session_asset_search_skips_implicit_project_fallback_and_unlink_in_schema() {
    use super::tools::{AssetSearchTool, AssetWriteTool};
    use qioqio_core::Tool as _;

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("untrusted_ws");
    std::fs::create_dir_all(&ws).unwrap();

    // No explicit project_dir, empty session_dir outside workspace, empty global_dir outside workspace.
    let cfg = AssetSpaceConfig {
        untrusted_repo: true,
        global_dir: Some(tmp.path().join("global_assets")),
        project_dir: None,
        session_dir: Some(tmp.path().join("session_assets")),
        ..Default::default()
    };
    let plugin = AssetSpacePlugin::new(cfg);
    let shared = plugin.shared_handle();
    let search_tool = AssetSearchTool::new(shared.clone());
    let write_tool = AssetWriteTool::new(shared);

    // Schema must advertise "unlink" in action enum.
    let schema = write_tool.spec().parameters_schema;
    let actions: Vec<&str> = schema["properties"]["action"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        actions.contains(&"unlink"),
        "asset_write schema must include 'unlink', got {actions:?}"
    );

    // Fresh session scope="all" must return empty result instead of untrusted workspace error.
    let ctx = tool_ctx(&ws, &[]);
    let out = search_tool
        .execute(json!({"mode": "query", "scope": "all"}), &ctx)
        .await
        .unwrap();
    assert!(
        !out.is_error,
        "fresh untrusted asset_search(scope=all) should succeed empty, got: {}",
        out.content
    );
    let parsed: Value = serde_json::from_str(&out.content).unwrap();
    assert_eq!(parsed["count"], 0);
}

#[tokio::test]
async fn m16_turn1_catalog_compaction_anchor_per_session_isolation_and_custom_fact_vault() {
    use qioqio_core::{AgentRunOutcome, ChatMessage, ModelHookContext, RunTermination, TokenUsage};

    use crate::m05_context_hygiene::{ContextHygieneConfig, ContextHygienePlugin};
    use crate::m15_fact_cloud::{FactCloudPlugin, FactCloudPluginConfig};
    use crate::state_bridge::DigestAnchorProvider;

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let sess_a = tmp.path().join("sess_a");
    let sess_b = tmp.path().join("sess_b");
    let facts_dir = tmp.path().join("facts");

    let plugin = Arc::new(
        AssetSpacePlugin::new(AssetSpaceConfig {
            global_dir: Some(tmp.path().join("glob")),
            project_dir: None,
            session_dir: None,
            facts_dir: Some(facts_dir.clone()),
            facts_write_vault: "engagement/bench".to_owned(),
            inject_session_hint: true,
            untrusted_repo: true,
            ..AssetSpaceConfig::default()
        })
        .with_redactor(Arc::new(Redactor::new(&[
            "LIT_SECRET_REDACTOR_TOKEN".to_owned()
        ]))),
    );

    let tools = plugin.tools();
    let write_tool = tools.iter().find(|t| t.spec().name == "asset_write").unwrap();

    // Seed Session A with 2 entities, 1 secret note, and 1 verified link; Session B stays empty.
    let ctx_a_tool = tool_ctx(&ws, &[("QIOQIO_ASSET_SESSION_DIR", sess_a.to_str().unwrap())]);
    let ent1 = serde_json::from_str::<Value>(
        &write_tool
            .execute(
                json!({
                    "action": "put",
                    "scope": "session",
                    "kind": "entity",
                    "title": "Ingress Proxy",
                    "summary": "Reverse proxy entrypoint",
                    "content": "proxy host"
                }),
                &ctx_a_tool,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    let ent1_id = ent1["asset_id"].as_str().unwrap().to_owned();

    let ent2 = serde_json::from_str::<Value>(
        &write_tool
            .execute(
                json!({
                    "action": "put",
                    "scope": "session",
                    "kind": "entity",
                    "title": "Internal API",
                    "summary": "Upstream service",
                    "content": "api host"
                }),
                &ctx_a_tool,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    let ent2_id = ent2["asset_id"].as_str().unwrap().to_owned();

    let sec_note = serde_json::from_str::<Value>(
        &write_tool
            .execute(
                json!({
                    "action": "put",
                    "scope": "session",
                    "kind": "note",
                    "title": "SECRET_TITLE_MUST_NOT_LEAK",
                    "summary": "SECRET_SUMMARY_MUST_NOT_LEAK",
                    "content": "SECRET_BODY_MUST_NOT_LEAK",
                    "sensitivity": "secret"
                }),
                &ctx_a_tool,
            )
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    let sec_note_id = sec_note["asset_id"].as_str().unwrap().to_owned();

    write_tool
        .execute(
            json!({
                "action": "link",
                "scope": "session",
                "src_id": ent1_id,
                "rel": "forwards_to",
                "dst_id": ent2_id,
                "link_state": "verified"
            }),
            &ctx_a_tool,
        )
        .await
        .unwrap();

    // Link secret note too so render_digest_anchor must mask secret titles in BOTH Nodes and Links.
    write_tool
        .execute(
            json!({
                "action": "link",
                "scope": "session",
                "src_id": sec_note_id,
                "rel": "authenticates",
                "dst_id": ent2_id,
                "link_state": "verified"
            }),
            &ctx_a_tool,
        )
        .await
        .unwrap();

    // 1. Promote normal asset -> fact_cloud MUST land in configured `engagement/bench` vault.
    let prom = write_tool
        .execute(
            json!({
                "action": "promote",
                "scope": "session",
                "asset_id": ent1_id,
                "target_scope": "fact_cloud"
            }),
            &ctx_a_tool,
        )
        .await
        .unwrap();
    assert!(!prom.is_error, "promote failed: {}", prom.content);
    let prom_json: Value = serde_json::from_str(&prom.content).unwrap();
    assert_eq!(prom_json["vault"], "engagement/bench");
    let fstore = FactStore::open_dir(&facts_dir).unwrap();
    let fsum = fstore
        .catalog_summary(&["engagement/bench".to_owned()], None)
        .unwrap();
    assert_eq!(fsum.total_active, 1);

    // 2. Concurrent Session A & Session B hooks: A gets live catalog + anchor, B gets neither!
    let pctx_a = plugin_ctx(&ws);
    let pctx_b = plugin_ctx(&ws);
    let mut start_a = AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::from([(
            "QIOQIO_ASSET_SESSION_DIR".to_owned(),
            sess_a.to_string_lossy().into_owned(),
        )]),
        metadata: BTreeMap::new(),
    };
    let mut start_b = AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::from([(
            "QIOQIO_ASSET_SESSION_DIR".to_owned(),
            sess_b.to_string_lossy().into_owned(),
        )]),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx_a, &mut start_a).await.unwrap();
    plugin.before_agent(&pctx_b, &mut start_b).await.unwrap();

    // Turn 1 (`step == 0`, matching HarnessEngine's 0-indexed ModelHookContext::step) injects
    // live catalog for A once, nothing for empty B, and Turn 2 (`step == 1`) does NOT duplicate.
    let mut msgs_a = vec![ChatMessage::user("start A")];
    let mut mask_a = None;
    let mut mctx_a = ModelHookContext {
        step: 0,
        static_system_prefix: "",
        messages: &mut msgs_a,
        tools: &[],
        visible_tool_mask: &mut mask_a,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx_a, &mut mctx_a).await.unwrap();
    assert_eq!(msgs_a.len(), 2);
    assert!(msgs_a[1].content.contains("[AssetSpace M16 Catalog]"));
    assert!(msgs_a[1].content.contains("3 assets"));
    assert!(msgs_a[1].content.contains("2 links (2 verified"));
    assert!(!msgs_a[1].content.contains("SECRET_TITLE_MUST_NOT_LEAK"));
    assert!(!msgs_a[1].content.contains("SECRET_SUMMARY_MUST_NOT_LEAK"));
    assert!(!msgs_a[1].content.contains("SECRET_BODY_MUST_NOT_LEAK"));

    let mut mctx_a_step1 = ModelHookContext {
        step: 1,
        static_system_prefix: "",
        messages: &mut msgs_a,
        tools: &[],
        visible_tool_mask: &mut mask_a,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx_a, &mut mctx_a_step1).await.unwrap();
    assert_eq!(msgs_a.len(), 2, "step 1 must not double-inject catalog");

    // `--resume` starts with a fresh before_agent and step >= 1 (e.g. step == 5): must inject once.
    let pctx_resume = plugin_ctx(&ws);
    let mut start_resume = start_a.clone();
    plugin.before_agent(&pctx_resume, &mut start_resume).await.unwrap();
    let mut msgs_res = vec![ChatMessage::user("resumed prompt")];
    let mut mask_res = None;
    let mut mctx_res = ModelHookContext {
        step: 5,
        static_system_prefix: "",
        messages: &mut msgs_res,
        tools: &[],
        visible_tool_mask: &mut mask_res,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx_resume, &mut mctx_res).await.unwrap();
    assert_eq!(msgs_res.len(), 2, "--resume first turn must receive live M16 catalog");
    let mut mctx_res_next = ModelHookContext {
        step: 6,
        static_system_prefix: "",
        messages: &mut msgs_res,
        tools: &[],
        visible_tool_mask: &mut mask_res,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx_resume, &mut mctx_res_next).await.unwrap();
    assert_eq!(msgs_res.len(), 2, "--resume subsequent turn must not duplicate catalog");

    let mut msgs_b = vec![ChatMessage::user("start B")];
    let mut mask_b = None;
    let mut mctx_b = ModelHookContext {
        step: 0,
        static_system_prefix: "",
        messages: &mut msgs_b,
        tools: &[],
        visible_tool_mask: &mut mask_b,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx_b, &mut mctx_b).await.unwrap();
    assert_eq!(msgs_b.len(), 1, "empty session B must not receive catalog noise");

    // 3. DigestAnchorProvider on M16 + M15 integrates cleanly with M05::pre_compact while preserving blackboard.
    let anchor_a = plugin
        .render_digest_anchor(&pctx_a)
        .await
        .unwrap()
        .expect("session A compaction anchor");
    assert!(anchor_a.contains("[AssetSpace M16 Session Anchor]"));
    assert!(anchor_a.contains("Ingress Proxy"));
    assert!(anchor_a.contains("forwards_to"));
    assert!(anchor_a.contains("[redacted-secret] [secret]"));
    assert!(anchor_a.contains("[redacted-secret] --(authenticates, verified)--> Internal API"));
    assert!(!anchor_a.contains("SECRET_TITLE_MUST_NOT_LEAK"));
    assert!(!anchor_a.contains("SECRET_SUMMARY_MUST_NOT_LEAK"));
    assert!(!anchor_a.contains("SECRET_BODY_MUST_NOT_LEAK"));
    assert!(plugin.render_digest_anchor(&pctx_b).await.unwrap().is_none());

    // M16 with `inject_session_hint = false` MUST return None from render_digest_anchor.
    let m16_no_hint = AssetSpacePlugin::new(AssetSpaceConfig {
        global_dir: Some(tmp.path().join("glob")),
        session_dir: Some(sess_a.clone()),
        inject_session_hint: false,
        untrusted_repo: true,
        ..AssetSpaceConfig::default()
    });
    assert!(m16_no_hint.render_digest_anchor(&pctx_a).await.unwrap().is_none());

    let m15_plugin = Arc::new(FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir: facts_dir.clone(),
        read_vaults: vec!["engagement/bench".to_owned()],
        write_vault: "engagement/bench".to_owned(),
        inject_session_hint: true,
        untrusted_repo: true,
        ..FactCloudPluginConfig::default()
    }));
    let m15_anchor = m15_plugin
        .render_digest_anchor(&pctx_a)
        .await
        .unwrap()
        .expect("M15 anchor");
    assert!(m15_anchor.contains("[FactCloud M15 Anchor]"));
    assert!(m15_anchor.contains("1 active"));

    // Blind M15 (`inject_session_hint = false`) MUST emit None anchor.
    let m15_blind = FactCloudPlugin::new(FactCloudPluginConfig {
        facts_dir,
        read_vaults: vec!["engagement/bench".to_owned()],
        write_vault: "engagement/bench".to_owned(),
        inject_session_hint: false,
        untrusted_repo: true,
        ..FactCloudPluginConfig::default()
    });
    assert!(m15_blind.render_digest_anchor(&pctx_a).await.unwrap().is_none());

    // M05 pre_compact embeds fallback blackboard + M15 + M16 anchors together!
    pctx_a
        .blackboard
        .write(qioqio_core::BlackboardEntry::new(
            "todo/active",
            qioqio_core::BlackboardLayer::Core,
            qioqio_core::BlackboardEntryKind::Finding,
            json!({"items": [{"content": "Verify upstream auth", "status": "in_progress"}]}),
            pctx_a.agent_id.clone(),
        ))
        .await
        .unwrap();
    let m05 = ContextHygienePlugin::new(ContextHygieneConfig::default())
        .with_digest_anchor_provider(Arc::clone(&m15_plugin) as Arc<dyn DigestAnchorProvider>)
        .with_digest_anchor_provider(Arc::clone(&plugin) as Arc<dyn DigestAnchorProvider>);
    let mut compact_ctx = qioqio_core::CompactContext {
        pinned_constraints: Vec::new(),
        messages: vec![ChatMessage::user("initial objective")],
        target_token_budget: 4000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };
    m05.pre_compact(&pctx_a, &mut compact_ctx).await.unwrap();
    let summary = compact_ctx.compacted_summary.expect("compaction summary produced");
    assert!(summary.contains("todo/active"), "blackboard snapshot must not be displaced: {summary}");
    assert!(summary.contains("[FactCloud M15 Anchor]"), "M15 anchor missing: {summary}");
    assert!(summary.contains("[AssetSpace M16 Session Anchor]"), "M16 anchor missing: {summary}");

    // 4. after_agent clears cached session env cleanly.
    let mut dummy_out = AgentRunOutcome {
        task_id: qioqio_core::TaskId::new(),
        agent_id: pctx_a.agent_id.clone(),
        executor_kind: ExecutorKind::Native,
        final_output: String::new(),
        steps: 1,
        usage: TokenUsage::default(),
        termination: RunTermination::Completed,
        verified: true,
        head_event_id: None,
    };
    plugin.after_agent(&pctx_a, &mut dummy_out).await.unwrap();
    assert!(plugin.render_digest_anchor(&pctx_a).await.unwrap().is_none());
}

#[tokio::test]
async fn asset_write_put_infers_inline_from_attrs_or_summary_without_content() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let sess = tmp.path().join("sess");

    let plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        global_dir: Some(tmp.path().join("glob")),
        project_dir: None,
        session_dir: Some(sess),
        ..AssetSpaceConfig::default()
    });
    let tools = plugin.tools();
    let write_tool = tools.iter().find(|t| t.spec().name == "asset_write").unwrap();
    let ctx = tool_ctx(&ws, &[]);

    let attrs_only = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "Structured attrs-only record",
                "attrs": {"endpoint": "http://example.local:8080", "status": "open"}
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!attrs_only.is_error, "attrs-only put should infer inline: {}", attrs_only.content);
    let parsed_attrs: Value = serde_json::from_str(&attrs_only.content).unwrap();
    assert_eq!(parsed_attrs["storage_mode"], "inline");

    let summary_only = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "entity",
                "title": "Summary-only record",
                "summary": "Backend service on port 9000"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!summary_only.is_error, "summary-only put should infer inline: {}", summary_only.content);
    let parsed_sum: Value = serde_json::from_str(&summary_only.content).unwrap();
    assert_eq!(parsed_sum["storage_mode"], "inline");

    let empty_put = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "No body at all"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(empty_put.is_error, "put without content/summary/attrs/path must still error");
}

#[tokio::test]
async fn session_anchor_prioritizes_authored_notes_over_bridged_entities_and_preserves_footer() {
    use crate::state_bridge::{AssetSyncProvider, BridgeAssetInput, DigestAnchorProvider};

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let sess = tmp.path().join("sess");

    let plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        session_dir: Some(sess.clone()),
        project_dir: None,
        global_dir: None,
        inject_session_hint: true,
        untrusted_repo: true,
        ..AssetSpaceConfig::default()
    });
    let pctx = plugin_ctx(&ws);
    let mut start_ctx = AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::from([(
            "QIOQIO_ASSET_SESSION_DIR".to_owned(),
            sess.to_string_lossy().into_owned(),
        )]),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start_ctx).await.unwrap();

    // Populate 10 bridged surface entities first (simulating M17 bridge flood).
    let bridged: Vec<BridgeAssetInput> = (0..10)
        .map(|i| BridgeAssetInput {
            title: format!("http://10.0.0.1:8000/surface_{i}/very/long/path/segment"),
            kind: "surface".to_owned(),
            status: "discovered".to_owned(),
            vantage: String::new(),
            scope_dims: vec!["method:GET".to_owned()],
            summary: Some("prio=80".to_owned()),
            location: None,
            evidence_event_id: None,
            source_unit_id: None,
        })
        .collect();
    plugin
        .sync_frontier_assets(&pctx, &bridged)
        .await
        .unwrap();

    // Now author 1 high-value note via asset_write.
    let tools = plugin.tools();
    let write_tool = tools.iter().find(|t| t.spec().name == "asset_write").unwrap();
    let sess_str = sess.to_string_lossy().into_owned();
    let tctx = tool_ctx(&ws, &[("QIOQIO_ASSET_SESSION_DIR", sess_str.as_str())]);
    let res = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "Verified Settlement Invariant",
                "summary": "Escrow credits before transfer filter",
                "content": "Full verified notes"
            }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!res.is_error, "put failed: {}", res.content);

    // Unconfigured project scope error must advertise configured scopes cleanly.
    let bad_scope = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "project",
                "kind": "note",
                "title": "Wrong scope",
                "content": "body"
            }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(bad_scope.is_error);
    assert!(
        bad_scope.content.contains("configured scopes: [session"),
        "expected configured scope hint: {}",
        bad_scope.content
    );

    let anchor = plugin
        .render_digest_anchor(&pctx)
        .await
        .unwrap()
        .expect("anchor rendered");
    assert!(
        anchor.contains("Verified Settlement Invariant — Escrow credits before transfer filter"),
        "authored note + summary must rank ahead of 10 bridged entities:\n{anchor}"
    );
    assert!(
        anchor.ends_with("for full note details."),
        "closing asset_search guidance must never be chopped mid-sentence:\n{anchor}"
    );
}

#[tokio::test]
async fn semantic_sieve_reranks_session_anchor_without_leaking_secret_assets() {
    use crate::semantic_sieve::SemanticSieveHandle;
    use crate::state_bridge::DigestAnchorProvider;
    use qioqio_core::{FinishReason, LlmProvider, LlmRequest, LlmResponse, TokenUsage};
    use std::sync::Mutex as StdMutex;

    struct CaptureSieveLlm {
        captured_prompt: Arc<StdMutex<String>>,
        response: String,
    }
    #[async_trait::async_trait]
    impl LlmProvider for CaptureSieveLlm {
        fn provider_id(&self) -> &str {
            "stub-m16-sieve"
        }
        async fn complete(&self, req: LlmRequest) -> qioqio_core::CoreResult<LlmResponse> {
            let prompt_txt = req
                .messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            *self.captured_prompt.lock().unwrap() = prompt_txt;
            Ok(LlmResponse {
                model: req.model,
                content: self.response.clone(),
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
    let sess = tmp.path().join("sess");

    let base_plugin = AssetSpacePlugin::new(AssetSpaceConfig {
        session_dir: Some(sess.clone()),
        project_dir: None,
        global_dir: None,
        inject_session_hint: true,
        untrusted_repo: true,
        ..AssetSpaceConfig::default()
    });
    let tools = base_plugin.tools();
    let write_tool = tools.iter().find(|t| t.spec().name == "asset_write").unwrap();
    let sess_str = sess.to_string_lossy().into_owned();
    let tctx = tool_ctx(&ws, &[("QIOQIO_ASSET_SESSION_DIR", sess_str.as_str())]);

    // Write 1 older high-value target note, then 6 newer distracting notes + 1 secret asset.
    let target_res = write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "TARGET_OLD_CONTRACT_MAP",
                "summary": "Exact Escrow and Safe addresses",
                "content": "0x1111"
            }),
            &tctx,
        )
        .await
        .unwrap();
    let target_id = serde_json::from_str::<Value>(&target_res.content).unwrap()["asset_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let target_short: String = target_id.chars().take(8).collect();

    for i in 0..6 {
        write_tool
            .execute(
                json!({
                    "action": "put",
                    "scope": "session",
                    "kind": "note",
                    "title": format!("Newer distractor note #{i}"),
                    "content": "distractor"
                }),
                &tctx,
            )
            .await
            .unwrap();
    }
    write_tool
        .execute(
            json!({
                "action": "put",
                "scope": "session",
                "kind": "note",
                "title": "TOP_SECRET_PRIVATE_KEY_9999",
                "sensitivity": "secret",
                "content": "sk-secret-must-never-leave-host"
            }),
            &tctx,
        )
        .await
        .unwrap();

    let captured = Arc::new(StdMutex::new(String::new()));
    let sieve_llm = Arc::new(CaptureSieveLlm {
        captured_prompt: Arc::clone(&captured),
        response: format!(r#"{{"selected_ids":["{target_short}"]}}"#),
    });
    let plugin = base_plugin.with_semantic_sieve(
        SemanticSieveHandle::new(sieve_llm, "flash-sieve", 5_000),
        true,
    );
    let pctx = plugin_ctx(&ws);
    let mut start_ctx = AgentStartContext {
        static_system_prefix: String::new(),
        work_dir: ws.clone(),
        sandbox_handle: None,
        env: BTreeMap::from([(
            "QIOQIO_ASSET_SESSION_DIR".to_owned(),
            sess.to_string_lossy().into_owned(),
        )]),
        metadata: BTreeMap::new(),
    };
    plugin.before_agent(&pctx, &mut start_ctx).await.unwrap();

    let anchor = plugin
        .render_digest_anchor(&pctx)
        .await
        .unwrap()
        .expect("anchor rendered");
    let prompt_seen = captured.lock().unwrap().clone();
    assert!(
        !prompt_seen.contains("TOP_SECRET_PRIVATE_KEY_9999"),
        "secret asset title must NEVER be sent to SemanticSieve LLM: {prompt_seen}"
    );
    let first_node_line = anchor
        .lines()
        .find(|l| l.starts_with("- "))
        .expect("at least one node line");
    assert!(
        first_node_line.contains("TARGET_OLD_CONTRACT_MAP"),
        "SemanticSieve-selected asset must rank #1 in anchor; got:\n{anchor}"
    );
}
