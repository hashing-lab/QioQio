use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, CoreError, CoreResult, SessionId, Tool, ToolContext, ToolRegistry,
    canonical_json_string,
};
use qioqio_tools::{
    DEFAULT_SUBAGENT_MAX_STEPS, DEFAULT_SUBAGENT_TOKEN_BUDGET_PCT, MuxConfig, MuxSessionManager,
    SpawnSubagentTool, SubagentDelegate, SubagentOutcome, SubagentRequest, SubagentStrategy,
    register_atomic_tools, register_session_tools,
};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::sync::watch;

struct MockSubagentDelegate {
    recorded: Mutex<Vec<SubagentRequest>>,
}

impl MockSubagentDelegate {
    fn new() -> Self {
        Self {
            recorded: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl SubagentDelegate for MockSubagentDelegate {
    async fn spawn(&self, _ctx: &ToolContext, req: SubagentRequest) -> CoreResult<SubagentOutcome> {
        let executor = req.executor.clone();
        self.recorded.lock().unwrap().push(req);
        Ok(SubagentOutcome {
            summary: format!("completed via {executor}"),
            evidence_event_ids: vec!["evt-101".to_owned(), "evt-102".to_owned()],
            file_line_refs: vec!["src/vault.rs:42".to_owned()],
            used_steps: 4,
            used_tokens: 1200,
            serialized_due_to_429: executor.starts_with("acp:"),
            aborted: false,
            subagent_id: None,
            effective_model_tier: None,
            frontier_slot_busy: false,
            branch_group_id: None,
        })
    }
}

fn test_ctx(root: &Path) -> ToolContext {
    ToolContext::new(SessionId::new(), AgentId::new(), root.to_path_buf())
}

#[test]
fn spawn_subagent_schema_is_canonical_and_concurrency_safe() {
    let delegate = Arc::new(MockSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(delegate.clone());
    let spec = tool.spec();
    assert_eq!(spec.name, "spawn_subagent");
    assert!(!spec.read_only);
    assert!(tool.is_concurrency_safe());

    let schema_val = Value::Object(
        spec.parameters_schema
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    assert_eq!(
        spec.canonical_schema_json(),
        canonical_json_string(&schema_val)
    );

    let ws = tempdir().unwrap();
    let mux = Arc::new(
        MuxSessionManager::new(
            MuxConfig {
                force_builtin: true,
                ..MuxConfig::default()
            },
            ws.path(),
        )
        .unwrap(),
    );
    let mut reg = ToolRegistry::new();
    register_atomic_tools(&mut reg).unwrap();
    assert_eq!(reg.len(), 8);
    register_session_tools(&mut reg, mux, Some(delegate)).unwrap();
    assert_eq!(reg.len(), 10);
    assert!(reg.get_registered("spawn_subagent").is_some());
}

#[tokio::test]
async fn spawn_subagent_enforces_defaults_caps_readonly_and_propagates_outcome() {
    let ws = tempdir().unwrap();
    let ctx = test_ctx(ws.path());
    let delegate = Arc::new(MockSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(delegate.clone());

    // Default slices: max_steps = 12, token_budget_pct = 25, strategy = StaticSearch, executor = native
    let out = tool
        .execute(
            json!({
                "task": "Inspect auth checks",
                "target_files": ["src/auth.rs"],
                "roster_role": "hunter",
                "context_notes": "Focus on privilege escalation"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error);
    assert_eq!(out.metadata.get("strategy"), Some(&json!("static_search")));
    assert_eq!(out.metadata["max_steps"], json!(DEFAULT_SUBAGENT_MAX_STEPS));
    assert_eq!(
        out.metadata["token_budget_pct"],
        json!(DEFAULT_SUBAGENT_TOKEN_BUDGET_PCT)
    );
    assert_eq!(
        out.metadata["evidence_event_ids"],
        json!(["evt-101", "evt-102"])
    );
    assert_eq!(out.metadata["file_line_refs"], json!(["src/vault.rs:42"]));
    assert_eq!(out.metadata["used_steps"], json!(4));
    assert_eq!(out.metadata["used_tokens"], json!(1200));

    // Requesting max_steps > 12 is capped to 12, and acp:* executor is routed
    let acp_out = tool
        .execute(
            json!({
                "task": "Verify PoC",
                "executor": "acp:claude",
                "strategy": "compile_exec",
                "max_steps": 50,
                "token_budget_pct": 20
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(acp_out.metadata["max_steps"], json!(12));
    assert_eq!(acp_out.metadata["serialized_due_to_429"], json!(true));

    {
        let recorded = delegate.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].strategy, SubagentStrategy::StaticSearch);
        assert_eq!(recorded[0].max_steps, Some(12));
        assert_eq!(recorded[0].token_budget_pct, Some(25));
        assert_eq!(recorded[0].roster_role.as_deref(), Some("hunter"));
        assert_eq!(recorded[1].executor, "acp:claude");
        assert_eq!(recorded[1].strategy, SubagentStrategy::CompileExec);
        assert_eq!(recorded[1].max_steps, Some(12));
        assert_eq!(recorded[1].token_budget_pct, Some(20));
    }

    // read_only context blocks CompileExec but allows StaticSearch
    let ro_ctx = ctx.clone().with_read_only(true);
    let ro_err = tool
        .execute(
            json!({"task": "Run tests", "strategy": "compile_exec"}),
            &ro_ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(ro_err, CoreError::SafetyViolation(_)));

    let ro_ok = tool
        .execute(
            json!({"task": "Search callers", "strategy": "static_search"}),
            &ro_ctx,
        )
        .await
        .unwrap();
    assert!(!ro_ok.is_error);

    // Invalid inputs rejected
    for bad in [
        json!({"task": "   "}),
        json!({"task": "x", "executor": "acp:"}),
        json!({"task": "x", "executor": "unknown"}),
        json!({"task": "x", "max_steps": 0}),
        json!({"task": "x", "token_budget_pct": 0}),
        json!({"task": "x", "token_budget_pct": 26}),
        json!({"task": "x", "target_files": ["../secret.rs"]}),
    ] {
        assert!(
            tool.execute(bad.clone(), &ctx).await.is_err(),
            "expected invalid payload to fail: {bad}"
        );
    }

    // Cancelled context rejected
    let (tx, rx) = watch::channel(true);
    let _keep = tx;
    let cancelled = tool
        .execute(json!({"task": "x"}), &ctx.with_cancel(rx))
        .await
        .unwrap_err();
    assert!(matches!(cancelled, CoreError::Cancelled));
}

#[tokio::test]
async fn spawn_subagent_supports_configurable_caps_work_dir_wall_secs_and_env() {
    let ws = tempdir().unwrap();
    let sub_dir = ws.path().join("isolated_worker");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let ctx = test_ctx(ws.path());
    let delegate = Arc::new(MockSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(delegate.clone())
        .with_caps(200, 50)
        .with_max_wall_secs_cap(1800);

    let out = tool
        .execute(
            json!({
                "task": "Run extended isolated work",
                "strategy": "compile_exec",
                "max_steps": 180,
                "token_budget_pct": 40,
                "max_wall_secs": 2400,
                "work_dir": sub_dir.to_string_lossy(),
                "env": { "CUSTOM_SCOPE": "worker-1" }
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error);
    assert_eq!(out.metadata.get("strategy"), Some(&json!("compile_exec")));
    assert_eq!(out.metadata["max_steps"], json!(180));
    assert_eq!(out.metadata["token_budget_pct"], json!(40));

    {
        let recorded = delegate.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].max_steps, Some(180));
        assert_eq!(recorded[0].token_budget_pct, Some(40));
        assert_eq!(recorded[0].max_wall_secs, Some(1800));
        assert_eq!(
            recorded[0].work_dir.as_deref(),
            Some(sub_dir.to_string_lossy().as_ref())
        );
        assert_eq!(
            recorded[0].env.get("CUSTOM_SCOPE").map(String::as_str),
            Some("worker-1")
        );
    }

    // Reject dangerous loader-hijack env vars and relative traversal work_dir
    for bad in [
        json!({"task": "x", "work_dir": "../escape"}),
        json!({"task": "x", "max_wall_secs": 0}),
        json!({"task": "x", "env": {"LD_PRELOAD": "/tmp/evil.so"}}),
    ] {
        assert!(
            tool.execute(bad.clone(), &ctx).await.is_err(),
            "expected invalid subagent arg to fail: {bad}"
        );
    }
}

#[tokio::test]
async fn spawn_subagent_respects_configurable_default_strategy() {
    let ws = tempdir().unwrap();
    let ctx = test_ctx(ws.path());
    let delegate = Arc::new(MockSubagentDelegate::new());
    let tool = SpawnSubagentTool::new(delegate.clone())
        .with_default_strategy(SubagentStrategy::CompileExec);

    let spec = tool.spec();
    assert_eq!(
        spec.parameters_schema["properties"]["strategy"]["default"],
        json!("compile_exec")
    );

    // Omitting `strategy` inherits the configured CompileExec default.
    let out = tool
        .execute(json!({"task": "Run source audit with shell tools"}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error);
    assert_eq!(
        out.metadata.get("strategy"),
        Some(&json!("compile_exec")),
        "omitting strategy must emit effective default strategy in metadata"
    );
    {
        let recorded = delegate.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].strategy, SubagentStrategy::CompileExec);
    }

    // Explicit `strategy: "static_search"` still overrides cleanly.
    tool.execute(
        json!({"task": "Pure read-only search", "strategy": "static_search"}),
        &ctx,
    )
    .await
    .unwrap();
    {
        let recorded = delegate.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[1].strategy, SubagentStrategy::StaticSearch);
    }
}

#[tokio::test]
async fn spawn_subagent_unlimited_defaults_and_explicit_budget_controls() {
    let ws = tempdir().unwrap();
    let ctx = test_ctx(ws.path());
    let delegate = Arc::new(MockSubagentDelegate::new());

    // Legacy bounded mode keeps `max_tokens` / `compaction_max_tokens` out of spec so
    // cyber benchmark golden ToolSpec hashes stay unchanged.
    let bounded = SpawnSubagentTool::new(delegate.clone()).with_caps(12, 25);
    let bounded_props = bounded.spec().parameters_schema["properties"].clone();
    assert!(bounded_props.get("max_tokens").is_none());
    assert!(bounded_props.get("compaction_max_tokens").is_none());

    // Interactive Desktop mode (`max_steps_cap = 0`, `max_wall_secs_cap = 0`) defaults to
    // unlimited while exposing explicit `max_tokens` and `compaction_max_tokens` controls.
    let interactive = SpawnSubagentTool::new(delegate.clone())
        .with_caps(0, 25)
        .with_max_wall_secs_cap(0);
    let props = interactive.spec().parameters_schema["properties"].clone();
    assert!(props.get("max_tokens").is_some());
    assert!(props.get("compaction_max_tokens").is_some());
    assert!(props["max_steps"].get("default").is_none());

    // Omitting limits leaves max_steps / max_tokens / max_wall_secs / compaction_max_tokens as None.
    interactive
        .execute(json!({"task": "Long autonomous research"}), &ctx)
        .await
        .unwrap();
    // Explicit user-requested caps pass through cleanly.
    interactive
        .execute(
            json!({
                "task": "Bounded 30m audit",
                "max_steps": 80,
                "max_tokens": 2_500_000,
                "max_wall_secs": 1800,
                "compaction_max_tokens": 128_000
            }),
            &ctx,
        )
        .await
        .unwrap();

    {
        let recorded = delegate.recorded.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].max_steps, None);
        assert_eq!(recorded[0].max_tokens, None);
        assert_eq!(recorded[0].max_wall_secs, None);
        assert_eq!(recorded[0].compaction_max_tokens, None);

        assert_eq!(recorded[1].max_steps, Some(80));
        assert_eq!(recorded[1].max_tokens, Some(2_500_000));
        assert_eq!(recorded[1].max_wall_secs, Some(1800));
        assert_eq!(recorded[1].compaction_max_tokens, Some(128_000));
    }

    for bad in [
        json!({"task": "x", "max_tokens": 0}),
        json!({"task": "x", "compaction_max_tokens": 100}),
    ] {
        assert!(
            interactive.execute(bad.clone(), &ctx).await.is_err(),
            "expected invalid budget arg to fail: {bad}"
        );
    }
}
