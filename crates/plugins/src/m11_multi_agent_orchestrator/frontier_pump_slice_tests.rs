use std::path::PathBuf;

use qioqio_core::{
    AgentId, BudgetLimits, ChatMessage, DefaultSessionState, InMemoryBlackboardStore,
    InMemoryEventLog, Role, SessionId, ToolCallId,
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

#[tokio::test]
async fn probe_guard_coalesces_cold_start_focus_stall_and_contract_block_into_one_user_tail() {
    use crate::m02_progressive_skills::{
        ActiveSkillContract, ImprintPriority, ImprintTriggerSpec, SkillImprintSpec,
        StaticSkillCommandGuardPlugin, compile_skill_imprints,
    };
    use crate::m11_multi_agent_orchestrator::frontier_pump_gear::{
        FocusEscalationConfig, SlotGear, SlotGearController,
    };
    use crate::m11_multi_agent_orchestrator::slice_projection::ProbeProgressTracker;

    let specs = vec![
        SkillImprintSpec {
            id: "cold_card".to_owned(),
            priority: ImprintPriority::Normal,
            trigger: ImprintTriggerSpec::WorkerColdStart,
            body: "Cold start guidance.".to_owned(),
            decay_turns: 1,
            cooldown_turns: 4,
            max_fires_per_session: None,
            suppress_during_wrapup: None,
            suppress_on_ledger_delta: false,
            cancel_on_tools: Vec::new(),
            cancel_on_args_regex: None,
            require_tools_unlocked: Vec::new(),
        },
        SkillImprintSpec {
            id: "focus_card".to_owned(),
            priority: ImprintPriority::High,
            trigger: ImprintTriggerSpec::GearFocusEnter,
            body: "Focus mode guidance.".to_owned(),
            decay_turns: 2,
            cooldown_turns: 4,
            max_fires_per_session: None,
            suppress_during_wrapup: None,
            suppress_on_ledger_delta: false,
            cancel_on_tools: Vec::new(),
            cancel_on_args_regex: None,
            require_tools_unlocked: Vec::new(),
        },
        SkillImprintSpec {
            id: "stall_card".to_owned(),
            priority: ImprintPriority::High,
            trigger: ImprintTriggerSpec::StallWarning { min_stall_steps: 2 },
            body: "Pivot strategy now.".to_owned(),
            decay_turns: 2,
            cooldown_turns: 4,
            max_fires_per_session: None,
            suppress_during_wrapup: None,
            suppress_on_ledger_delta: true,
            cancel_on_tools: Vec::new(),
            cancel_on_args_regex: None,
            require_tools_unlocked: Vec::new(),
        },
        SkillImprintSpec {
            id: "block_card".to_owned(),
            priority: ImprintPriority::Critical,
            trigger: ImprintTriggerSpec::ContractRejected,
            body: "Use mux_session instead.".to_owned(),
            decay_turns: 2,
            cooldown_turns: 1,
            max_fires_per_session: None,
            suppress_during_wrapup: None,
            suppress_on_ledger_delta: false,
            cancel_on_tools: vec!["mux_session".to_owned()],
            cancel_on_args_regex: None,
            require_tools_unlocked: Vec::new(),
        },
    ];
    let contract = ActiveSkillContract {
        name: "synthetic_skill".to_owned(),
        sha256: "abc".to_owned(),
        unlock_tools: Vec::new(),
        forbid_cmd_patterns: vec![(
            "^blocked_interactive".to_owned(),
            regex::Regex::new("^blocked_interactive").unwrap(),
        )],
        forbid_cmd_hint: None,
        on_stop_check: Vec::new(),
        iron_rules: Vec::new(),
        reasoning_prohibitions: Vec::new(),
        imprints: compile_skill_imprints("synthetic_skill", &specs),
    };
    let static_guard = Arc::new(StaticSkillCommandGuardPlugin::new(vec![contract]));
    let progress = Arc::new(ProbeProgressTracker::new());
    let ctrl = Arc::new(SlotGearController::new(
        SlotGear::Probe,
        12,
        120,
        0,
        0,
        0,
        FocusEscalationConfig::default(),
        Arc::clone(&progress),
        None,
    ));
    let guard = ProbeRuntimeGuardPlugin::new(12, "wrap-json", None)
        .with_gear_controller(Arc::clone(&ctrl))
        .with_static_skill_guard(Arc::clone(&static_guard));
    let ctx = test_plugin_ctx();
    let tctx = ToolContext::new(
        ctx.session_id.clone(),
        ctx.agent_id.clone(),
        ctx.work_dir.clone(),
    );
    static_guard.register_delegated_session(&ctx.session_id);

    // Step 0: static_guard defers rendering to ProbeRuntimeGuardPlugin -> ONE coalesced user tail!
    let mut msgs = vec![ChatMessage::user("slice prompt")];
    let mut mask = None;
    let static_prefix = "FROZEN_PREFIX".to_owned();
    {
        let mut mctx = ModelHookContext {
            step: 0,
            static_system_prefix: &static_prefix,
            messages: &mut msgs,
            tools: &[],
            visible_tool_mask: &mut mask,
            pinned_constraints: &[],
            role: "frontier_probe",
        };
        static_guard.before_model(&ctx, &mut mctx).await.unwrap();
        guard.before_model(&ctx, &mut mctx).await.unwrap();
    }
    assert_eq!(msgs.len(), 1, "must coalesce into existing trailing user message");
    assert!(msgs[0].content.contains("[Slice Budget:"));
    assert!(msgs[0].content.contains("id=\"cold_card\""));

    // Trigger ContractRejected through static_guard, plus escalate to Focus + record stall.
    let blocked = static_guard
        .wrap_tool_call(
            &ctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-blk"),
                "bash_pty",
                serde_json::json!({"command": "blocked_interactive run"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("nope")) })),
        )
        .await
        .unwrap();
    assert!(blocked.is_error);
    progress.record_gains(1, 0);
    assert!(ctrl.record_step_progress_and_maybe_escalate(1));
    assert_eq!(ctrl.gear(), SlotGear::Focus);

    // Record 3 identical tool calls -> loop_stall_steps == 2.
    for step in 1..=3 {
        let obs = ToolStepObservation::from_call_and_output(
            step,
            "exec_tool",
            &serde_json::json!({"k": "same"}),
            Some(0),
            false,
            "same",
            false,
        );
        let _ = ctrl.record_tool_activity(obs);
    }

    let mut msgs2 = vec![ChatMessage::user("next turn")];
    let mut mask2 = None;
    {
        let mut mctx = ModelHookContext {
            step: 4,
            static_system_prefix: &static_prefix,
            messages: &mut msgs2,
            tools: &[],
            visible_tool_mask: &mut mask2,
            pinned_constraints: &[],
            role: "frontier_probe",
        };
        static_guard.before_model(&ctx, &mut mctx).await.unwrap();
        guard.before_model(&ctx, &mut mctx).await.unwrap();
    }
    assert_eq!(msgs2.len(), 1);
    assert_eq!(msgs2[0].role, Role::User);
    assert!(msgs2[0].content.contains("id=\"block_card\""));
    assert!(msgs2[0].content.contains("id=\"focus_card\""));
    assert!(msgs2[0].content.contains("id=\"stall_card\""));
    assert!(!msgs2[0].content.contains("id=\"cold_card\""));
}

#[tokio::test]
async fn slice_projection_preserves_more_than_six_iron_rules() {
    use crate::m14_frontier_ledger::matrix::FrontierMatrix;

    let bb = InMemoryBlackboardStore::new();
    let (cell, _) = FrontierMatrix::upsert_cell(
        &bb,
        "target://surface",
        "aspect_a",
        1.0,
        false,
        &AgentId::from_string("seed"),
    )
    .await
    .unwrap();
    let rules: Vec<String> = (1..=9).map(|i| format!("IRON_RULE_{i}")).collect();
    let rendered = render_probe_slice_prompt(&cell, &[], &rules, 8);
    for i in 1..=9 {
        assert!(
            rendered.contains(&format!("IRON_RULE_{i}")),
            "missing IRON_RULE_{i} in slice projection"
        );
    }
}
