use super::*;
use crate::m04_state_blackboard::frontier::{
    DEFAULT_MAX_ENV_ERROR_RETRIES, FrontierCellUpdate, FrontierMatrix, FrontierUpdateKind,
};
use crate::m07_deterministic_verifier::{
    DeterministicVerifierOptions, DeterministicVerifierPlugin,
};
use qioqio_core::{
    AgentId, BudgetLimits, DefaultSessionState, EventLog, ExecutorKind, InMemoryBlackboardStore,
    InMemoryEventLog, PluginManager, SessionId, SessionState, StopVerdict, ToolRegistry,
};
use tempfile::TempDir;

#[tokio::test]
async fn m02_m07_env_error_retry_exhaustion_allows_stop_without_budget_exhaustion() {
    let dir = TempDir::new().unwrap();
    let sid = SessionId::new();
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = PluginContext {
        session_id: sid,
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    FrontierMatrix::upsert_cell(
        ctx.blackboard.as_ref(),
        "GET /api/flaky",
        "auth:unauth",
        1.0,
        false,
        &ctx.agent_id,
    )
    .await
    .unwrap();
    let m02 = Arc::new(ProgressiveSkillsPlugin::default());
    m02.contracts.write().await.upsert(
        &ctx.session_id,
        ActiveSkillContract {
            name: "cyber".to_owned(),
            sha256: String::new(),
            unlock_tools: Vec::new(),
            forbid_cmd_patterns: Vec::new(),
            on_stop_check: vec!["frontier_completeness".to_owned()],
            iron_rules: Vec::new(),
        },
    );
    let m07 = DeterministicVerifierPlugin::default().with_options(DeterministicVerifierOptions {
        enforce_frontier_completeness: true,
        ..Default::default()
    });
    let plugins = PluginManager::new(1);
    let mut tools = ToolRegistry::new();
    plugins.mount(m02, &mut tools).unwrap();
    plugins.mount(Arc::new(m07), &mut tools).unwrap();
    let stop = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 1,
        last_response: None,
        last_head_event_id: None,
        work_dir: ctx.work_dir.clone(),
        diagnostics: Vec::new(),
    };

    for attempt in 1..=DEFAULT_MAX_ENV_ERROR_RETRIES {
        let upd = FrontierMatrix::record_cell_result(
            ctx.blackboard.as_ref(),
            None,
            FrontierCellUpdate {
                surface_key: "GET /api/flaky".to_owned(),
                dimension: "auth:unauth".to_owned(),
                outcome: FrontierUpdateKind::EnvError,
                scope: None,
                evidence_event_id: format!("ev-timeout-{attempt}"),
                linked_new_facts: Vec::new(),
                notes: None,
                author: ctx.agent_id.clone(),
            },
            3,
        )
        .await
        .unwrap();
        if attempt < DEFAULT_MAX_ENV_ERROR_RETRIES {
            assert!(upd.cell.state.is_dispatchable());
            assert!(upd.cell.is_high_priority_remaining());
            assert!(matches!(
                plugins.dispatch_on_stop(&ctx, &stop).await.unwrap(),
                StopVerdict::Retry { .. }
            ));
        } else {
            assert!(!upd.cell.state.is_dispatchable());
            assert!(upd.cell.state.is_env_error_exhausted());
            assert!(!upd.cell.is_high_priority_remaining());
        }
    }

    let summary = FrontierMatrix::summary(ctx.blackboard.as_ref()).await.unwrap();
    assert_eq!(summary.env_error, 1);
    assert_eq!(summary.env_error_exhausted, 1);
    assert_eq!(summary.high_priority_remaining, 0);
    assert!(
        FrontierMatrix::pop_top_k(ctx.blackboard.as_ref(), 2, &ctx.agent_id)
            .await
            .unwrap()
            .is_empty(),
        "retry-exhausted EnvError cell must not be re-dispatched"
    );
    assert_eq!(
        plugins.dispatch_on_stop(&ctx, &stop).await.unwrap(),
        StopVerdict::Allow,
        "M02 + M07 must allow stop once remaining EnvError cells exhaust retries"
    );
}
