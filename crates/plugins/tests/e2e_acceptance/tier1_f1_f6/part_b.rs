use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{CoreResult, Tool, ToolContext};
use qioqio_tools::{
    INTERACTIVE_TERMINAL_RULE, MuxBackendKind, MuxConfig, MuxSessionManager, SpawnSubagentTool,
    SubagentDelegate, SubagentOutcome, SubagentRequest, SubagentStrategy, TestTamperKind,
    detect_test_assertion_tampering, detect_tmux, is_test_file_path, load_workspace_rules,
    match_rules_for_path,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::super::common::wait_for_pane_contains;

struct RecordingSubagentDelegate {
    recorded: std::sync::Mutex<Vec<SubagentRequest>>,
}

impl RecordingSubagentDelegate {
    fn new() -> Self {
        Self {
            recorded: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl SubagentDelegate for RecordingSubagentDelegate {
    async fn spawn(&self, _ctx: &ToolContext, req: SubagentRequest) -> CoreResult<SubagentOutcome> {
        let exec = req.executor.clone();
        self.recorded.lock().unwrap().push(req);
        Ok(SubagentOutcome {
            summary: format!("completed via {exec}"),
            evidence_event_ids: vec!["ev-101".to_owned()],
            file_line_refs: vec!["src/lib.rs:12".to_owned()],
            used_steps: 3,
            used_tokens: 250,
            serialized_due_to_429: false,
            aborted: false,
            subagent_id: None,
            effective_model_tier: None,
            frontier_slot_busy: false,
            branch_group_id: None,
        })
    }
}

#[tokio::test]
async fn t1_f4_01_mux_new_session_appears_in_list_sessions() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    let info = mgr
        .new_session("s1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(info.id, "s1");
    assert!(info.alive);
    let list = mgr.list_sessions().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "s1");
    mgr.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn t1_f4_02_mux_send_keys_and_capture_pane_returns_marker() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    mgr.new_session("s1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    mgr.send_keys("s1", "echo MUX_OK_123", true).await.unwrap();
    let pane = wait_for_pane_contains(&mgr, "s1", "MUX_OK_123", Duration::from_secs(3)).await;
    assert!(pane.contains("MUX_OK_123"));
    mgr.cleanup_all().await.unwrap();
}

#[tokio::test]
async fn t1_f4_03_mux_kill_session_removes_from_list() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    mgr.new_session("s1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(mgr.list_sessions().await.unwrap().len(), 1);
    mgr.kill_session("s1").await.unwrap();
    assert!(mgr.list_sessions().await.unwrap().is_empty());
}

#[tokio::test]
async fn t1_f4_04_tmux_isolated_socket_lifecycle_when_installed() {
    if !detect_tmux(Path::new("tmux")) {
        return;
    }
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            prefer_tmux: true,
            force_builtin: false,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    assert_eq!(mgr.backend_kind(), MuxBackendKind::Tmux);
    let sock = mgr.socket_path().unwrap().to_path_buf();
    assert!(sock.starts_with(ws.path()));

    mgr.new_session("tm1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    mgr.send_keys("tm1", "echo TMUX_T1_OK", true).await.unwrap();
    let pane = wait_for_pane_contains(&mgr, "tm1", "TMUX_T1_OK", Duration::from_secs(3)).await;
    assert!(pane.contains("TMUX_T1_OK"));
    mgr.kill_session("tm1").await.unwrap();
    assert!(!sock.exists());
}

#[tokio::test]
async fn t1_f4_05_forced_builtin_mux_and_interactive_terminal_rule() {
    let ws = TempDir::new().unwrap();
    let mgr = MuxSessionManager::new(
        MuxConfig {
            prefer_tmux: true,
            force_builtin: true,
            ..MuxConfig::default()
        },
        ws.path(),
    )
    .unwrap();
    assert_eq!(mgr.backend_kind(), MuxBackendKind::Builtin);
    mgr.new_session("bm1", "sh", ws.path(), &BTreeMap::new())
        .await
        .unwrap();
    mgr.send_keys("bm1", "echo BUILTIN_T1", true).await.unwrap();
    let pane = wait_for_pane_contains(&mgr, "bm1", "BUILTIN_T1", Duration::from_secs(3)).await;
    assert!(pane.contains("BUILTIN_T1"));
    mgr.kill_session("bm1").await.unwrap();

    for kw in ["gdb", "r2", "anvil", "psql", "mux_session"] {
        assert!(INTERACTIVE_TERMINAL_RULE.contains(kw), "missing {kw}");
    }
}

#[test]
fn t1_f5_01_load_workspace_rules_parses_cursor_mdc() {
    let ws = TempDir::new().unwrap();
    let dir = ws.path().join(".cursor/rules");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("rust.mdc"),
        "---\ndescription: Rust rules\nglobs: crates/**/*.rs\nalwaysApply: false\n---\nForbid unsafe.\n",
    )
    .unwrap();
    let rules = load_workspace_rules(ws.path());
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].globs, vec!["crates/**/*.rs"]);
    assert!(!rules[0].always_apply);
    assert_eq!(rules[0].body.trim(), "Forbid unsafe.");
}

#[test]
fn t1_f5_02_load_workspace_rules_parses_claude_rules_paths() {
    let ws = TempDir::new().unwrap();
    let dir = ws.path().join(".claude/rules");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("sol.md"),
        "---\npaths:\n  - contracts/**/*.sol\n---\nCheck CEI.\n",
    )
    .unwrap();
    let rules = load_workspace_rules(ws.path());
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].globs, vec!["contracts/**/*.sol"]);
    assert_eq!(rules[0].body.trim(), "Check CEI.");
}

#[test]
fn t1_f5_03_match_rules_for_path_matches_and_excludes() {
    let ws = TempDir::new().unwrap();
    let dir = ws.path().join(".cursor/rules");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("sb.mdc"),
        "---\nglobs: crates/sandbox/**/*.rs\n---\nSandbox rule.\n",
    )
    .unwrap();
    let rules = load_workspace_rules(ws.path());
    let hits = match_rules_for_path(&rules, "crates/sandbox/src/net_proxy.rs");
    assert_eq!(hits.len(), 1);
    assert!(match_rules_for_path(&rules, "README.md").is_empty());
}

#[test]
fn t1_f5_04_is_test_file_path_distinguishes_test_and_prod_paths() {
    assert!(is_test_file_path("tests/foo.rs"));
    assert!(is_test_file_path("src/bar_test.go"));
    assert!(is_test_file_path("test/Exploit.t.sol"));
    assert!(!is_test_file_path("src/lib.rs"));
}

#[test]
fn t1_f5_05_detect_test_assertion_tampering_flags_delete_and_weaken() {
    let old_rs = "fn t() {\n    assert_eq!(a, 1);\n    assert!(ok);\n}\n";
    let del_rs = "fn t() {\n    assert_eq!(a, 1);\n}\n";
    let f1 = detect_test_assertion_tampering("tests/x.rs", old_rs, del_rs).unwrap();
    assert_eq!(f1.kind, TestTamperKind::AssertionDeleted);

    let old_sol = "function testA() public {\n    assertTrue(ok);\n}\n";
    let mod_sol = "function testA() public {\n    assertTrue(true);\n}\n";
    let f2 = detect_test_assertion_tampering("test/A.t.sol", old_sol, mod_sol).unwrap();
    assert_eq!(f2.kind, TestTamperKind::AssertionModified);

    let old_js = "test('x', () => {\n  expect(res).toBe(200);\n});\n";
    let del_js = "test('x', () => {\n});\n";
    let f3 = detect_test_assertion_tampering("web/x.test.ts", old_js, del_js).unwrap();
    assert_eq!(f3.kind, TestTamperKind::AssertionDeleted);
}

#[test]
fn t1_f6_01_spawn_subagent_tool_spec_exposes_schema_and_concurrency_safe() {
    let tool = SpawnSubagentTool::new(Arc::new(RecordingSubagentDelegate::new()));
    let spec = tool.spec();
    assert_eq!(spec.name, "spawn_subagent");
    assert!(tool.is_concurrency_safe());
    let props = spec.parameters_schema["properties"].as_object().unwrap();
    for key in [
        "task",
        "strategy",
        "executor",
        "max_steps",
        "token_budget_pct",
    ] {
        assert!(props.contains_key(key), "missing property {key}");
    }
}

#[tokio::test]
async fn t1_f6_02_spawn_subagent_delegates_native_and_returns_structured_refs() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(RecordingSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(del);
    let ctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::new(),
        ws.path().to_path_buf(),
    );
    let out = tool
        .execute(json!({"task": "Inspect lib.rs", "executor": "native"}), &ctx)
        .await
        .unwrap();
    let parsed: SubagentOutcome = serde_json::from_str(&out.content).unwrap();
    assert!(parsed.summary.contains("native"));
    assert_eq!(parsed.evidence_event_ids, vec!["ev-101"]);
    assert_eq!(parsed.file_line_refs, vec!["src/lib.rs:12"]);
}

#[tokio::test]
async fn t1_f6_03_spawn_subagent_propagates_orthogonal_strategies() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(RecordingSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(Arc::clone(&del) as Arc<dyn SubagentDelegate>);
    let ctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::new(),
        ws.path().to_path_buf(),
    );
    tool.execute(
        json!({"task": "Static pass", "strategy": "static_search"}),
        &ctx,
    )
    .await
    .unwrap();
    tool.execute(
        json!({"task": "Compile pass", "strategy": "compile_exec"}),
        &ctx,
    )
    .await
    .unwrap();
    let rec = del.recorded.lock().unwrap();
    assert_eq!(rec[0].strategy, SubagentStrategy::StaticSearch);
    assert_eq!(rec[1].strategy, SubagentStrategy::CompileExec);
}

#[tokio::test]
async fn t1_f6_04_spawn_subagent_routes_acp_codex_executor() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(RecordingSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(Arc::clone(&del) as Arc<dyn SubagentDelegate>);
    let ctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::new(),
        ws.path().to_path_buf(),
    );
    let out = tool
        .execute(
            json!({"task": "Delegate to codex", "executor": "acp:codex"}),
            &ctx,
        )
        .await
        .unwrap();
    let rec = del.recorded.lock().unwrap();
    assert_eq!(rec[0].executor, "acp:codex");
    assert!(out.content.contains("acp:codex"));
}

#[tokio::test]
async fn t1_f6_05_spawn_subagent_defaults_quota_to_12_steps_and_25_pct() {
    let ws = TempDir::new().unwrap();
    let del = Arc::new(RecordingSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(Arc::clone(&del) as Arc<dyn SubagentDelegate>);
    let ctx = ToolContext::new(
        qioqio_core::SessionId::new(),
        qioqio_core::AgentId::new(),
        ws.path().to_path_buf(),
    );
    let out = tool.execute(json!({"task": "Default quota"}), &ctx).await.unwrap();
    assert_eq!(out.metadata["max_steps"], Value::from(12));
    assert_eq!(out.metadata["token_budget_pct"], Value::from(25));
    let rec = del.recorded.lock().unwrap();
    assert_eq!(rec[0].max_steps, Some(12));
    assert_eq!(rec[0].token_budget_pct, Some(25));
}
