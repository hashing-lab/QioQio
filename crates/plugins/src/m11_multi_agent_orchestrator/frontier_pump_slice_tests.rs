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
            suppression_scope: crate::m02_progressive_skills::SuppressionScope::Session,
            suppress_window_turns: None,
            suppress_during_wrapup: None,
            suppress_on_ledger_delta: false,
            cancel_on_tools: Vec::new(),
            cancel_on_args_regex: None,
            require_tools_unlocked: Vec::new(),
            require_context_regex: None,
            suppress_on_history_regex: None,
        },
        SkillImprintSpec {
            id: "focus_card".to_owned(),
            priority: ImprintPriority::High,
            trigger: ImprintTriggerSpec::GearFocusEnter,
            body: "Focus mode guidance.".to_owned(),
            decay_turns: 2,
            cooldown_turns: 4,
            max_fires_per_session: None,
            suppression_scope: crate::m02_progressive_skills::SuppressionScope::Session,
            suppress_window_turns: None,
            suppress_during_wrapup: None,
            suppress_on_ledger_delta: false,
            cancel_on_tools: Vec::new(),
            cancel_on_args_regex: None,
            require_tools_unlocked: Vec::new(),
            require_context_regex: None,
            suppress_on_history_regex: None,
        },
        SkillImprintSpec {
            id: "stall_card".to_owned(),
            priority: ImprintPriority::High,
            trigger: ImprintTriggerSpec::StallWarning { min_stall_steps: 2 },
            body: "Pivot strategy now.".to_owned(),
            decay_turns: 2,
            cooldown_turns: 4,
            max_fires_per_session: None,
            suppression_scope: crate::m02_progressive_skills::SuppressionScope::Session,
            suppress_window_turns: None,
            suppress_during_wrapup: None,
            suppress_on_ledger_delta: true,
            cancel_on_tools: Vec::new(),
            cancel_on_args_regex: None,
            require_tools_unlocked: Vec::new(),
            require_context_regex: None,
            suppress_on_history_regex: None,
        },
        SkillImprintSpec {
            id: "block_card".to_owned(),
            priority: ImprintPriority::Critical,
            trigger: ImprintTriggerSpec::ContractRejected,
            body: "Use mux_session instead.".to_owned(),
            decay_turns: 2,
            cooldown_turns: 1,
            max_fires_per_session: None,
            suppression_scope: crate::m02_progressive_skills::SuppressionScope::Session,
            suppress_window_turns: None,
            suppress_during_wrapup: None,
            suppress_on_ledger_delta: false,
            cancel_on_tools: vec!["mux_session".to_owned()],
            cancel_on_args_regex: None,
            require_tools_unlocked: Vec::new(),
            require_context_regex: None,
            suppress_on_history_regex: None,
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
        synthesizer_rules: Vec::new(),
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

#[tokio::test]
async fn cold_worker_context_gate_and_prior_invocation_history_suppression() {
    use chrono::Utc;
    use tempfile::TempDir;

    use crate::m02_progressive_skills::{
        ActiveSkillContract, ImprintPriority, ImprintTriggerSpec, SkillImprintSpec,
        StaticSkillCommandGuardPlugin, compile_skill_imprints,
    };
    use crate::m11_multi_agent_orchestrator::reasoning_imprint::{
        SliceImprintSeedInput, build_slice_imprint_seeds,
    };
    use crate::m14_frontier_ledger::ledger::EvidenceRecord;
    use crate::m14_frontier_ledger::matrix::FrontierMatrix;
    use crate::m14_frontier_ledger::provenance::{EventSliceRef, PriorInvocationRecord};

    let tmp = TempDir::new().unwrap();
    let inv_dir = tmp.path().join("invocations");
    std::fs::create_dir_all(&inv_dir).unwrap();
    std::fs::write(inv_dir.join("sha_prev"), "runner_beta --flag input.dat").unwrap();

    let bb = InMemoryBlackboardStore::new();
    let (cell, _) = FrontierMatrix::upsert_cell(
        &bb,
        "http://service-a/item",
        "dataflow_and_input",
        1.0,
        false,
        &AgentId::from_string("seed"),
    )
    .await
    .unwrap();

    let ev = EvidenceRecord {
        id: "ev-1".to_owned(),
        kind: EvidenceKind::VerifiedFact,
        key: "obs/format".to_owned(),
        target_surface: Some("http://service-a/item".to_owned()),
        target_host: Some("service-a".to_owned()),
        value: serde_json::json!({"clue": "SIGNAL_A and SIGNAL_B detected"}),
        evidence_event_id: "e1".to_owned(),
        spill_path: None,
        supersedes: Vec::new(),
        reopen_scope: ReopenScope::None,
        ledger_version: 1,
        status: "active".to_owned(),
        verified_by_external: false,
        provenance: None,
        author: AgentId::from_string("seed"),
        recorded_at: Utc::now(),
    };
    let prior = PriorInvocationRecord {
        surface_key: "http://service-a/item".to_owned(),
        tool_name: "exec_tool".to_owned(),
        payload_sha256: "sha_prev".to_owned(),
        payload_artifact_path: "invocations/sha_prev".to_owned(),
        exit_code: Some(0),
        is_error: false,
        output_byte_len: 12,
        output_head_slice: EventSliceRef {
            event_id: "e0".to_owned(),
            byte_len: 12,
            head_excerpt: "prior ok".to_owned(),
        },
        yielded_ledger_delta: false,
        recorded_at: Utc::now(),
    };

    let (imprint_ctx, imprint_hist) = build_slice_imprint_seeds(SliceImprintSeedInput {
        mission_context: Some("Inspect service-a endpoint."),
        cell: &cell,
        bundled_cells: &[],
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        evidence: &[ev],
        fallback_core_facts: &[],
        curations: &[],
        prior_invocations: &[prior],
        artifacts_dir: Some(tmp.path()),
    });

    let mk = |id: &str, req: &str, sup: &str, body: &str| SkillImprintSpec {
        id: id.to_owned(),
        priority: ImprintPriority::Normal,
        trigger: ImprintTriggerSpec::WorkerColdStart,
        body: body.to_owned(),
        decay_turns: 1,
        cooldown_turns: 4,
        max_fires_per_session: Some(1),
        suppression_scope: crate::m02_progressive_skills::SuppressionScope::Session,
        suppress_window_turns: None,
        suppress_during_wrapup: None,
        suppress_on_ledger_delta: false,
        cancel_on_tools: Vec::new(),
        cancel_on_args_regex: None,
        require_tools_unlocked: Vec::new(),
        require_context_regex: Some(req.to_owned()),
        suppress_on_history_regex: Some(sup.to_owned()),
    };
    let specs = vec![
        mk("card_a", r"SIGNAL_A", r"\brunner_alpha\b", "Use runner_alpha."),
        mk("card_b", r"SIGNAL_B", r"\brunner_beta\b", "Use runner_beta."),
        mk("card_c", r"SIGNAL_C", r"\brunner_gamma\b", "Use runner_gamma."),
    ];
    let contract = ActiveSkillContract {
        name: "synthetic_cold".to_owned(),
        sha256: "def".to_owned(),
        unlock_tools: Vec::new(),
        forbid_cmd_patterns: Vec::new(),
        forbid_cmd_hint: None,
        on_stop_check: Vec::new(),
        iron_rules: Vec::new(),
        synthesizer_rules: Vec::new(),
        reasoning_prohibitions: Vec::new(),
        imprints: compile_skill_imprints("synthetic_cold", &specs),
    };
    let static_guard = Arc::new(StaticSkillCommandGuardPlugin::new(vec![contract]));
    let guard = ProbeRuntimeGuardPlugin::new(10, "wrap-json", None)
        .with_initial_imprint_context(imprint_ctx)
        .with_initial_imprint_history(imprint_hist)
        .with_static_skill_guard(Arc::clone(&static_guard));

    let ctx = test_plugin_ctx();
    let tctx = ToolContext::new(
        ctx.session_id.clone(),
        ctx.agent_id.clone(),
        ctx.work_dir.clone(),
    );
    let mut start = AgentStartContext {
        static_system_prefix: "FROZEN runner_alpha SIGNAL_C".to_owned(),
        work_dir: ctx.work_dir.clone(),
        sandbox_handle: None,
        env: Default::default(),
        metadata: Default::default(),
    };
    guard.before_agent(&ctx, &mut start).await.unwrap();

    // Turn 0: static_system_prefix mentions runner_alpha & SIGNAL_C, yet:
    // - card_a FIRES (SIGNAL_A in evidence, runner_alpha NOT in prior_invocations)
    // - card_b SUPPRESSED (runner_beta WAS in archived prior_invocations payload)
    // - card_c GATED (SIGNAL_C NOT in slice context)
    let mut msgs0 = vec![ChatMessage::user("<frontier_probe_slice>boilerplate</frontier_probe_slice>")];
    let mut mask0 = None;
    let frozen = start.static_system_prefix.clone();
    {
        let mut mctx = ModelHookContext {
            step: 0,
            static_system_prefix: &frozen,
            messages: &mut msgs0,
            tools: &[],
            visible_tool_mask: &mut mask0,
            pinned_constraints: &[],
            role: "frontier_probe",
        };
        static_guard.before_model(&ctx, &mut mctx).await.unwrap();
        guard.before_model(&ctx, &mut mctx).await.unwrap();
    }
    let tail0 = &msgs0[0].content;
    assert!(tail0.contains("id=\"card_a\""), "card_a should fire on matching slice evidence");
    assert!(!tail0.contains("id=\"card_b\""), "card_b must be suppressed by prior_invocations");
    assert!(!tail0.contains("id=\"card_c\""), "card_c must stay gated when context unmatched");

    // Mid-session tool execution discovers SIGNAL_C -> unlocks card_c dynamically on Turn 1.
    static_guard
        .wrap_tool_call(
            &ctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-mid"),
                "exec_tool",
                serde_json::json!({"command": "probe_next"}),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("observed SIGNAL_C here")) })),
        )
        .await
        .unwrap();

    let mut msgs1 = vec![ChatMessage::user("turn 1")];
    let mut mask1 = None;
    {
        let mut mctx = ModelHookContext {
            step: 1,
            static_system_prefix: &frozen,
            messages: &mut msgs1,
            tools: &[],
            visible_tool_mask: &mut mask1,
            pinned_constraints: &[],
            role: "frontier_probe",
        };
        static_guard.before_model(&ctx, &mut mctx).await.unwrap();
        guard.before_model(&ctx, &mut mctx).await.unwrap();
    }
    let tail1 = &msgs1[0].content;
    assert!(tail1.contains("id=\"card_c\""), "mid-session tool output must unlock card_c");
    assert!(!tail1.contains("id=\"card_a\""), "card_a already decayed");
    assert!(!tail1.contains("id=\"card_b\""), "card_b remains permanently suppressed");
}

#[tokio::test]
async fn probe_verdict_deviation_roundtrips_and_persists_on_tried_scope_record() {
    use qioqio_core::InMemoryBlackboardStore;
    use crate::m14_frontier_ledger::{FrontierCellUpdate, FrontierMatrix, FrontierUpdateKind};

    let raw = r#"{
        "outcome": "scoped_tried",
        "scope": "header_probe_v1",
        "untested_gap": "POST JSON body path",
        "deviation": "Handoff expected stateless JWT auth, but live service returned server-side opaque session cookie",
        "summary": "observed session mismatch"
    }"#;
    let parsed = parse_probe_verdict(raw);
    assert_eq!(parsed.outcome, FrontierUpdateKind::ScopedTried);
    assert_eq!(
        parsed.deviation.as_deref(),
        Some("Handoff expected stateless JWT auth, but live service returned server-side opaque session cookie")
    );
    let reserialized = serde_json::to_string(&parsed).expect("serialize ProbeVerdict");
    let roundtrip: ProbeVerdict = serde_json::from_str(&reserialized).expect("deserialize");
    assert_eq!(roundtrip.deviation, parsed.deviation);
    assert!(probe_verdict_schema_compact().contains("\"deviation\":"));

    // Persist into FrontierMatrix via FrontierCellUpdate and verify TriedScopeRecord + meta retain it.
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("probe-dev-test");
    let update = FrontierCellUpdate::new(
        "http://198.51.100.10:8080/session",
        "state_and_identity",
        FrontierUpdateKind::ScopedTried,
        "ev-dev-1",
        author,
    )
    .with_scope("header_probe_v1")
    .with_untested_gap("POST JSON body path")
    .with_deviation(parsed.deviation.clone().unwrap());

    let res = FrontierMatrix::record_cell_result(&store, None, update, 3)
        .await
        .expect("record cell result");
    assert_eq!(res.cell.tried_scopes.len(), 1);
    assert_eq!(
        res.cell.tried_scopes[0].deviation.as_deref(),
        parsed.deviation.as_deref()
    );
    assert_eq!(
        res.cell
            .meta
            .as_ref()
            .and_then(|m| m.get("last_deviation"))
            .and_then(serde_json::Value::as_str),
        parsed.deviation.as_deref()
    );
}
