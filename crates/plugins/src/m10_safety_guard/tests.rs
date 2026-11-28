use std::collections::BTreeMap;
use std::sync::Arc;

use qioqio_core::{
    AgentId, BudgetLimits, DefaultSessionState, ExecutorKind, InMemoryBlackboardStore,
    InMemoryEventLog, PluginContext, SessionId, ToolContext, ToolOutput,
};
use serde_json::json;
use tempfile::TempDir;

use super::path_guard::{filter_search_output_ai_ignore, filter_search_output_ai_ignore_with_args};

fn make_ctx(ws: &std::path::Path) -> (PluginContext, ToolContext) {
    let log = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::from_string("s-pg");
    let aid = AgentId::from_string("w");
    let pctx = PluginContext {
        session_id: sid.clone(),
        agent_id: aid.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: ws.to_path_buf(),
        work_dir: ws.to_path_buf(),
        session: Arc::new(DefaultSessionState::new(
            sid.clone(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        )),
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(sid, aid, ws.to_path_buf());
    (pctx, tctx)
}

#[test]
fn filter_search_output_subdir_handles_anchored_and_ast_grep_json() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::write(ws.join(".aiignore"), "/root_only.rs\nsub/secret.rs\n").unwrap();
    std::fs::write(ws.join("root_only.rs"), "fn r() {}\n").unwrap();
    std::fs::write(ws.join("sub/root_only.rs"), "fn ok() {}\n").unwrap();
    std::fs::write(ws.join("sub/secret.rs"), "fn sec() {}\n").unwrap();

    let (pctx, tctx) = make_ctx(ws);
    let mut out = ToolOutput::ok(
        json!([{"file":"./secret.rs","text":"s"},{"path":"./root_only.rs","text":"ok"}])
            .to_string(),
    )
    .with_metadata("match_count", json!(2));
    filter_search_output_ai_ignore_with_args(
        &pctx,
        &tctx,
        "ast_grep_wrapper",
        &json!({"path": "sub"}),
        &mut out,
    );
    assert_eq!(out.metadata.get("match_count"), Some(&json!(1)));
    assert!(!out.content.contains("secret.rs"));
    assert!(out.content.contains("root_only.rs"));
}

#[test]
fn filter_search_output_backcompat_and_ast_grep_text_subdir() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::write(ws.join(".aiignore"), "sub/secret.rs\nroot_secret.rs\n").unwrap();
    std::fs::write(ws.join("root_secret.rs"), "fn r() {}\n").unwrap();
    std::fs::write(ws.join("sub/secret.rs"), "fn s() {}\n").unwrap();
    std::fs::write(ws.join("sub/ok.rs"), "fn ok() {}\n").unwrap();

    let (pctx, tctx) = make_ctx(ws);
    let mut rg_root = ToolOutput::ok("root_secret.rs\nsub/ok.rs".to_owned())
        .with_metadata("mode", json!("files_with_matches"))
        .with_metadata("match_count", json!(2));
    filter_search_output_ai_ignore(&pctx, &tctx, "audited_rg", &mut rg_root);
    assert_eq!(rg_root.content, "sub/ok.rs");
    assert_eq!(rg_root.metadata.get("match_count"), Some(&json!(1)));

    let mut sg_text = ToolOutput::ok("./secret.rs:1:1:fn s() {}\n./ok.rs:1:1:fn ok() {}".to_owned());
    filter_search_output_ai_ignore_with_args(
        &pctx,
        &tctx,
        "ast_grep_wrapper",
        &json!({"path": "sub"}),
        &mut sg_text,
    );
    assert_eq!(sg_text.content, "./ok.rs:1:1:fn ok() {}");
}
