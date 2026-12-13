use std::path::PathBuf;

use qioqio_core::{
    AgentId, BudgetLimits, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog,
    SessionId,
};

use super::*;

fn test_plugin_ctx() -> PluginContext {
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    PluginContext {
        session_id: sid,
        agent_id: AgentId::from_string("probe"),
        executor_kind: ExecutorKind::Native,
        workspace_root: PathBuf::from("/tmp"),
        work_dir: PathBuf::from("/tmp"),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: Default::default(),
    }
}

#[tokio::test]
async fn probe_guard_on_stop_retries_once_on_early_prose_only() {
    let guard = ProbeRuntimeGuardPlugin::new(12, "wrap-json", None)
        .with_expected_json(ProbeExpectedJson::ProbeVerdict);
    let ctx = test_plugin_ctx();

    let prose_stop = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 1,
        last_response: Some("Slice complete — all findings saved to file.".to_owned()),
        last_head_event_id: None,
        work_dir: PathBuf::from("/tmp"),
        diagnostics: Vec::new(),
    };
    assert!(matches!(
        guard.on_stop(&ctx, &prose_stop).await.unwrap(),
        HookDecision::Retry { .. }
    ));

    let second_stop = StopContext {
        stop_retry_count: 1,
        ..prose_stop.clone()
    };
    assert!(matches!(
        guard.on_stop(&ctx, &second_stop).await.unwrap(),
        HookDecision::Continue
    ));

    let json_stop = StopContext {
        last_response: Some(r#"{"outcome":"verified","summary":"ok"}"#.to_owned()),
        ..prose_stop
    };
    assert!(matches!(
        guard.on_stop(&ctx, &json_stop).await.unwrap(),
        HookDecision::Continue
    ));
}

#[test]
fn parse_probe_verdict_recovers_missing_value_target_surface_and_partial_bad_entries() {
    let raw = r#"{"outcome":"scoped_tried","scope":"s1","new_facts":[{"key":"k1","kind":"verified_fact","target_surface":"http://h/a"},{"bad":true}],"new_invariants":[{"key":"inv1","rule":"r1","host":"h","priority":"high"}],"summary":"ok"}"#;
    assert!(has_valid_probe_verdict_json(raw));
    let v = parse_probe_verdict(raw);
    assert_eq!(v.outcome, FrontierUpdateKind::ScopedTried);
    assert_eq!(v.scope.as_deref(), Some("s1"));
    assert_eq!(v.new_facts.len(), 1);
    assert_eq!(v.new_facts[0].key, "k1");
    assert_eq!(v.new_facts[0].target.as_deref(), Some("http://h/a"));
    assert_eq!(v.new_facts[0].value, Value::Null);
    assert_eq!(v.new_invariants.len(), 1);
    assert!(probe_verdict_schema_compact().contains("\"expandable\":true"));
}

#[tokio::test]
async fn post_salvage_recency_imprint_injects_into_dynamic_tail_without_mutating_prefix() {
    let skill_rule = "PROHIBITED: Never simulate transforms manually; run a script.";
    let guard = ProbeRuntimeGuardPlugin::new(12, "wrap-json", None)
        .with_reasoning_prohibitions(vec![skill_rule.to_owned()]);
    let ctx = test_plugin_ctx();
    let static_prefix = "FROZEN_STATIC_PREFIX".to_owned();

    // Before any salvage trigger, before_model adds no discipline imprint.
    let mut turn_msgs = vec![ChatMessage::user("start probe")];
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 1,
        static_system_prefix: &static_prefix,
        messages: &mut turn_msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "frontier_probe",
    };
    guard.before_model(&ctx, &mut mctx).await.unwrap();
    assert!(!turn_msgs.last().unwrap().content.contains(skill_rule));

    // Record a salvage on this worker's hook (as ReasoningPhaseGuardProvider::stream does).
    guard
        .reasoning_imprint
        .hook()
        .record(qioqio_llm::SalvageTrigger::RepetitiveSimulation);

    // Next 3 turns carry the decaying dynamic tail imprint; 4th turn cleanly clears it.
    for expected_turns_left in [3usize, 2, 1] {
        let mut msgs = vec![ChatMessage::user("tool result")];
        let mut mask = None;
        let mut mctx = ModelHookContext {
            step: 2,
            static_system_prefix: &static_prefix,
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
            role: "frontier_probe",
        };
        guard.before_model(&ctx, &mut mctx).await.unwrap();
        let tail = &msgs.last().unwrap().content;
        assert!(tail.contains(skill_rule));
        assert!(tail.contains(&format!("{expected_turns_left} turns left")));
        assert_eq!(static_prefix, "FROZEN_STATIC_PREFIX");
    }

    let mut msgs = vec![ChatMessage::user("after decay")];
    let mut mask = None;
    let mut mctx = ModelHookContext {
        step: 6,
        static_system_prefix: &static_prefix,
        messages: &mut msgs,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "frontier_probe",
    };
    guard.before_model(&ctx, &mut mctx).await.unwrap();
    assert!(!msgs.last().unwrap().content.contains(skill_rule));
}

#[test]
fn parse_probe_verdict_maps_llm_outage_to_env_error_without_cell_decay() {
    let err = "probe execution error: [transient:exhausted] all healthy providers in failover pool failed: [tier:402] insufficient balance";
    assert!(is_llm_outage_error(err));
    let verdict = parse_probe_verdict(err);
    assert_eq!(verdict.outcome, FrontierUpdateKind::EnvError);

    let cooldown = "probe execution error: [transient:cooldown] all providers in cooldown";
    assert!(is_llm_outage_error(cooldown));
    assert_eq!(parse_probe_verdict(cooldown).outcome, FrontierUpdateKind::EnvError);

    assert!(!is_llm_outage_error("normal probe completed with no match"));
}
