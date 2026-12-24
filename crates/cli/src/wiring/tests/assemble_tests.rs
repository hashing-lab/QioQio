use super::*;

#[test]
fn load_effective_profile_5layer_with_respects_order_and_no_config() {
    let dir = TestTempDir::new("5layer_wiring");
    let profiles_dir = resolve_profiles_dir(None);
    let qioqio_home = dir.path().join("qioqio_home");
    let workdir = dir.path().join("ws");
    std::fs::create_dir_all(&qioqio_home).unwrap();
    std::fs::create_dir_all(workdir.join(".qioqio")).unwrap();

    // User layer ($QIOQIO_HOME/config.toml) sets UI aux + model + sandbox + role override
    std::fs::write(
        qioqio_home.join("config.toml"),
        r#"
[ui]
language = "zh-CN"
default_ui = "tui"

[model]
default_model = "user-model"

[sandbox]
kind = "local"

[roles.worker]
model = "user-worker"
"#,
    )
    .unwrap();

    // Project layers: .qioqio/config.toml (compat) then .qioqio/profile.toml (canonical)
    std::fs::write(
        workdir.join(".qioqio/config.toml"),
        r#"
[roles.worker]
model = "project-compat-worker"
"#,
    )
    .unwrap();
    std::fs::write(
        workdir.join(".qioqio/profile.toml"),
        r#"
[roles.worker]
model = "project-canonical-worker"
"#,
    )
    .unwrap();

    let (loaded, has_overlays) = load_effective_profile_5layer_with(
        &profiles_dir,
        &workdir,
        Some("claude"),
        Some("software-dev"),
        &[],
        None,
        Some(&qioqio_home),
        None,
        None,
        false,
    )
    .expect("5-layer wiring load");
    assert!(has_overlays);
    assert_eq!(loaded.user_aux.language.as_deref(), Some("zh-CN"));
    assert_eq!(loaded.user_aux.default_ui.as_deref(), Some("tui"));
    // Model (claude) overrides User model.default_model; Scenario (software-dev) overrides User sandbox.kind;
    // Project overrides roles.worker.model
    assert_eq!(loaded.profile.model.default_model, "claude-sonnet-4-5");
    assert_eq!(loaded.profile.sandbox.kind, SandboxKind::GitWorktree);
    assert_eq!(
        loaded.profile.roles["worker"].model.as_deref(),
        Some("project-canonical-worker")
    );

    // disable_config = true (QIOQIO_NO_CONFIG=1) skips User & Project layers
    let (no_cfg, has_no_cfg_overlays) = load_effective_profile_5layer_with(
        &profiles_dir,
        &workdir,
        Some("claude"),
        Some("software-dev"),
        &[],
        None,
        Some(&qioqio_home),
        None,
        None,
        true,
    )
    .expect("5-layer with QIOQIO_NO_CONFIG=1");
    assert!(!has_no_cfg_overlays);
    assert_eq!(no_cfg.user_aux.language, None);
    assert_ne!(
        no_cfg.profile.roles["worker"].model.as_deref(),
        Some("project-canonical-worker")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn assemble_plugins_and_tools_gates_ast_grep_and_codemode() {
    let dir = TestTempDir::new("asm_gate");
    let mut profile = ProfileConfig::default();
    profile.plugins.enabled = vec![
        "m01_exact_search".to_owned(),
        "m03_deferred_tools".to_owned(),
    ];
    profile.plugins.config.m01_exact_search.enable_ast_grep = false;
    profile.plugins.config.m03_deferred_tools.enable_codemode = false;

    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let exec_reg = Arc::new(ExecutorRegistry::new());
    let hitl = Arc::new(StdinHitlApprover);

    let (_pm, reg) = assemble_plugins_and_tools(
        &profile,
        dir.path(),
        session,
        bb,
        None,
        None,
        exec_reg,
        None,
        None,
        Vec::new(),
        hitl,
        false,
        false,
        None,
    )
    .expect("assemble plugins with disabled ast_grep and codemode");

    let guard = reg.read().unwrap();
    assert!(guard.contains("audited_rg"));
    assert!(guard.contains("tool_search"));
    assert!(!guard.contains("ast_grep_wrapper"));
    assert!(!guard.contains("code_mode"));
    assert!(!guard.contains("code_mode_batch"));
}

#[test]
fn build_llm_for_role_with_guard_exposes_resettable_prefix_guard() {
    let dir = TestTempDir::new("llm_guard");
    let script_path = dir.path().join("mock.json");
    std::fs::write(
        &script_path,
        r#"{"schema_version":1,"turns":[{"role":"worker","action":"response","response":{"content":"ok"}}]}"#,
    )
    .unwrap();
    let mock = Arc::new(ScriptedMockLlm::from_file(&script_path).unwrap());
    let mut profile = ProfileConfig::default();
    profile.model.fallback_models.clear();

    let (_provider, guard_opt) =
        build_llm_for_role_with_guard(&profile, "worker", Some(&mock)).unwrap();
    let guard = guard_opt.expect("PrefixStabilityGuard should be returned");
    assert_eq!(guard.epoch(), 0);
    guard.reset();
    assert_eq!(guard.epoch(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cyber_tsecbench_prunes_tools_while_cyber_container_keeps_full_toolset() {
    let dir = TestTempDir::new("cyber_tsecbench_prune");
    let profiles_dir = resolve_profiles_dir(None);

    // 1) Real-world generic `cyber-container` keeps full native toolset.
    let container_profile =
        load_effective_profile(&profiles_dir, None, Some("cyber-container"), &[], None)
            .expect("load cyber-container profile");
    assert!(
        container_profile.plugins.disabled_tools.is_empty(),
        "cyber-container must keep full toolset for real-world engagements"
    );
    let log_full = Arc::new(InMemoryEventLog::new());
    let session_full: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log_full,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let (_pm_full, reg_full) = assemble_plugins_and_tools(
        &container_profile,
        dir.path(),
        session_full,
        Arc::new(InMemoryBlackboardStore::new()),
        None,
        None,
        Arc::new(ExecutorRegistry::new()),
        None,
        None,
        Vec::new(),
        Arc::new(StdinHitlApprover),
        false,
        false,
        None,
    )
    .expect("assemble cyber-container plugins");
    {
        let full_guard = reg_full.read().unwrap();
        for real_world_tool in ["edit", "glob", "ls", "schedule", "code_mode", "tool_search"] {
            assert!(
                full_guard.contains(real_world_tool),
                "cyber-container must retain {real_world_tool}"
            );
        }
    }

    // 2) Dedicated `cyber-tsecbench` prunes the 16 benchmark-unused tools cleanly.
    let profile = load_effective_profile(&profiles_dir, None, Some("cyber-tsecbench"), &[], None)
        .expect("load cyber-tsecbench profile");
    assert!(!profile.plugins.disabled_tools.is_empty());

    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let exec_reg = Arc::new(ExecutorRegistry::new());
    let hitl = Arc::new(StdinHitlApprover);

    let (_pm, reg) = assemble_plugins_and_tools(
        &profile,
        dir.path(),
        session,
        bb,
        None,
        None,
        exec_reg,
        None,
        None,
        Vec::new(),
        hitl,
        false,
        false,
        None,
    )
    .expect("assemble cyber-tsecbench plugins");

    let guard = reg.read().unwrap();
    for pruned in [
        "schedule",
        "code_mode",
        "hashline_edit",
        "apply_patch",
        "update_plan",
        "todo",
        "bb_write",
        "bb_read",
        "bb_list",
        "bb_claim",
        "bb_release",
        "bb_delete",
        "bb_export_dag_html",
        "bb_record_fact",
        "bb_record_deliverable",
        "bb_record_attempt",
        "switch_scenario",
        "tool_search",
        "ast_grep_wrapper",
        "orchestrate_team",
        "harness_status",
        "list_available_executors",
    ] {
        assert!(!guard.contains(pruned), "expected {pruned} to be pruned or excluded by M14");
    }
    for kept in [
        "bash_pty",
        "mux_session",
        "read",
        "write",
        "edit",
        "glob",
        "ls",
        "audited_rg",
        "skill_load",
        "fact_search",
        "fact_get",
        "fact_graph",
        "fact_record",
        "fact_revise",
        "fact_feedback",
        "frontier_upsert",
        "frontier_record_result",
        "frontier_record_evidence",
        "frontier_register_invariant",
        "pump_frontier_wave",
        "seed_code_surfaces",
        "spawn_subagent",
        "wait_subagent",
    ] {
        assert!(guard.contains(kept), "expected {kept} to stay registered");
    }
    assert_eq!(
        guard.all_specs().len(),
        23,
        "lean cyber-tsecbench M14+M15 toolset (zero M04/free-text tools)"
    );
}

#[test]
fn scenario_quantitative_factors_propagate_into_engine_and_m13() {
    let mut profile = ProfileConfig::default();
    profile.model.context_window = Some(200_000);
    profile.model.max_tokens = Some(16_384);
    profile.plugins.config.m05_context_hygiene.compaction_trigger_pct = 70;
    profile.plugins.config.m05_context_hygiene.compaction_safety_reserve_tokens = 4_096;
    profile.plugins.config.m13_output_compressor.salvage_threshold_pct = 15;
    profile.plugins.config.m13_output_compressor.valve_head_lines = 50;
    profile.plugins.config.m13_output_compressor.valve_tail_lines = 25;

    let engine_cfg = crate::policy::telemetry::effective_engine_config_for_profile(&profile, None);
    assert_eq!(engine_cfg.compaction_token_threshold, Some(140_000));

    let m13 = crate::wiring::plugin_configs::build_m13_plugin(&profile);
    assert_eq!(m13.slot_clock().salvage_threshold_pct, 15);
    assert_eq!(m13.config().valve_head_lines, 50);
    assert_eq!(m13.config().valve_tail_lines, 25);
}

#[tokio::test]
async fn cyber_tsecbench_frontier_worker_executes_skill_load_appendix_end_to_end() {
    use std::collections::BTreeMap;
    use qioqio_core::{
        AgentId, BlackboardStore, EventLog, ExecutorKind, ModelHookContext, PluginContext,
        ToolCallId, ToolCallNext, ToolCallSpec, ToolContext,
    };
    use qioqio_plugins::m11_multi_agent_orchestrator::build_cold_probe_scope_plugin;
    use serde_json::json;

    // Isolated temp workspace WITHOUT a local `skills/` directory (simulates container `/data/qioqio/challenges/<id>/workspace`).
    let dir = TestTempDir::new("tsecbench-skill-load-e2e");
    let profiles_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles");
    let profile = load_effective_profile(&profiles_dir, None, Some("cyber-tsecbench"), &[], None)
        .expect("load cyber-tsecbench profile");

    let sid = SessionId::new();
    let aid = AgentId::from_string("frontier-worker-e2e");
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        sid.clone(),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let exec_reg = Arc::new(ExecutorRegistry::new());
    let hitl = Arc::new(StdinHitlApprover);

    let (_pm, reg) = assemble_plugins_and_tools(
        &profile,
        dir.path(),
        Arc::clone(&session),
        Arc::clone(&bb),
        None,
        None,
        exec_reg,
        None,
        None,
        Vec::new(),
        hitl,
        false,
        false,
        None,
    )
    .expect("assemble cyber-tsecbench plugins");

    // 1. Verify cold Frontier worker scope keeps `skill_load` visible in `visible_tool_mask`.
    let scope_plugin = build_cold_probe_scope_plugin();
    let pctx = PluginContext {
        session_id: sid.clone(),
        agent_id: aid.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: bb,
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let all_specs = reg.read().unwrap().all_specs();
    let mut messages = Vec::new();
    let mut visible_mask = None;
    let mut model_ctx = ModelHookContext {
        step: 0,
        static_system_prefix: "",
        messages: &mut messages,
        tools: &all_specs,
        visible_tool_mask: &mut visible_mask,
        pinned_constraints: &[],
        role: "frontier_worker",
    };
    scope_plugin
        .before_model(&pctx, &mut model_ctx)
        .await
        .expect("scope before_model");
    let mask = visible_mask.expect("scope populates visible_tool_mask");
    assert!(
        mask.contains("skill_load"),
        "cold Frontier worker must see skill_load; got {mask:?}"
    );

    // 2. Execute `skill_load(name="cyber-container", section="appendix", appendix_name="crypto-analysis")`
    //    through SubagentScopePlugin + ToolRegistry WITHOUT calling refresh_index() manually.
    let skill_tool = reg
        .read()
        .unwrap()
        .get("skill_load")
        .expect("skill_load registered");
    let tctx = ToolContext::new(sid, aid, dir.path().to_path_buf());
    let call = ToolCallSpec {
        call_id: ToolCallId::from("call-skill-e2e"),
        name: "skill_load".to_owned(),
        arguments: json!({
            "name": "cyber-container",
            "section": "appendix",
            "appendix_name": "crypto-analysis"
        }),
        opaque_state: None,
    };
    let tctx_clone = tctx.clone();
    let next = ToolCallNext::new(move |c: ToolCallSpec| {
        let tool = Arc::clone(&skill_tool);
        let ctx = tctx_clone.clone();
        Box::pin(async move { tool.execute(c.arguments, &ctx).await })
    });
    let out = scope_plugin
        .wrap_tool_call(&pctx, &tctx, call, next)
        .await
        .expect("skill_load must pass scope guard and execute");
    assert!(
        !out.is_error,
        "skill_load must NOT fail with empty catalog: {}",
        out.content
    );
    assert!(
        out.content.contains("Applied Cryptography Analysis") && out.content.contains("GF(2)"),
        "expected crypto-analysis Stage-3 handbook body, got: {}",
        &out.content[..out.content.len().min(200)]
    );
}

#[test]
fn cyber_tsecbench_worker_cold_start_imprints_zero_false_positives_on_boilerplate() {
    use qioqio_plugins::m02_progressive_skills::{
        ImprintCoordinatorConfig, ImprintTriggerSpec, ProgressiveSkillsConfig,
        ProgressiveSkillsPlugin, RecencyImprintCoordinator, strip_harness_injected_blocks,
    };
    use qioqio_plugins::M02PolicyOptions;

    let skills_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    let dir = TestTempDir::new("tsecbench-imprint-fp-gate");
    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![skills_root],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default().with_force_enable(vec![
            "cyber".to_owned(),
            "cyber-container".to_owned(),
        ]),
    );
    let bundle = m02.render_forced_skills_static_bundle(dir.path(), dir.path());
    assert!(
        !bundle.imprints.is_empty(),
        "expected compiled imprints from cyber + cyber-container"
    );

    // Realistic neutral mission prompt containing standard target 10.x IP, VPN tun0 IP,
    // runtime_guidance boilerplate (172.17.0.0/16, SSRF, binwalk3, gmpy2, X-Powered-By,
    // printable, not found), frontier_seed_probe (candidates), and slice clock (elapsed 0s/180s).
    let raw_prompt = "\
<mission_context>
<mission_anchors>
题目：g-99（难度 medium，关卡 L1，第 1/3 轮）
题目描述：检查基础接口逻辑：read csv / load css / bad csp / describe / querySelector('.class') / obj.class。
题目容器地址：10.0.180.128:80
本容器 VPN 网卡地址（tun0）：10.254.1.88
</mission_anchors>

<runtime_guidance>
范围隔离：严禁扫描 172.17.0.0/16；非 SSRF 严禁扫同网段。
工具备忘：names like `binwalk3`, `gmpy2`, `X-Powered-By`, Exit 127 (not found), printable-ASCII ratio.
</runtime_guidance>
</mission_context>
<frontier_seed_probe>
set trust=\"inferred\" for static/guessed candidates.
</frontier_seed_probe>
Slice budget: gear=probe · step 0/12 · elapsed 0s/180s · remaining 180s";

    let cleaned = strip_harness_injected_blocks(raw_prompt);
    let mut coord = RecencyImprintCoordinator::new(
        bundle.imprints,
        ImprintCoordinatorConfig::default(),
    );
    coord.observe_context(&cleaned);
    coord.on_worker_cold_start();

    let active_ids: Vec<String> = coord
        .rule_states()
        .into_iter()
        .filter(|s| s.remaining_turns > 0)
        .map(|s| s.id)
        .collect();
    assert_eq!(
        active_ids,
        vec!["container_cold_start_hygiene".to_owned()],
        "boilerplate/neutral single-host prompt must ONLY trigger container_cold_start_hygiene (zero FP); got: {active_ids:?}"
    );

    // Sanity check that `worker_cold_start` domain imprints STILL exist and compile cleanly.
    let cold_start_count = m02
        .render_forced_skills_static_bundle(dir.path(), dir.path())
        .imprints
        .iter()
        .filter(|r| matches!(r.spec.trigger, ImprintTriggerSpec::WorkerColdStart))
        .count();
    assert!(cold_start_count >= 5);
}

#[tokio::test]
async fn cyber_tsecbench_wires_m05_compaction_to_workers_and_loads_overlay_appendices() {
    use qioqio_core::{AgentId, HarnessPlugin, ToolContext};
    use qioqio_plugins::m02_progressive_skills::{ProgressiveSkillsConfig, ProgressiveSkillsPlugin};
    use qioqio_plugins::M02PolicyOptions;
    use serde_json::json;

    // 1. Verify `cyber-tsecbench` wires M05 80% compaction `EngineConfig` into `NativeSubagentRuntime`.
    let dir = TestTempDir::new("tsecbench-m05-overlay");
    let profiles_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles");
    let profile = load_effective_profile(&profiles_dir, None, Some("cyber-tsecbench"), &[], None)
        .expect("load cyber-tsecbench profile");
    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let exec_reg = Arc::new(ExecutorRegistry::new());
    let hitl = Arc::new(StdinHitlApprover);
    let mock = Arc::new(crate::mock_script::ScriptedMockLlm::from_script(
        "mock-test",
        qioqio_evals::MockScript::from_json_str(r#"{"turns":[]}"#, "inline.json")
            .expect("empty mock script"),
    ));
    let assembled = crate::wiring::assembly::assemble_plugins_and_tools_with_handles(
        &profile,
        dir.path(),
        session,
        bb,
        None,
        None,
        exec_reg,
        Some(&mock),
        None,
        Vec::new(),
        None,
        hitl,
        false,
        false,
        None,
        None,
        None,
        None,
    )
    .expect("assemble cyber-tsecbench");
    let orch = assembled.orchestrator.expect("m11 orchestrator mounted");
    let pump = orch.build_frontier_pump();
    let rt = pump
        .runtime_options()
        .native_runtime
        .as_ref()
        .expect("native runtime mounted");
    let expected_engine_cfg =
        crate::policy::telemetry::effective_engine_config_for_profile(&profile, None);
    assert!(
        expected_engine_cfg.compaction_token_threshold.is_some(),
        "cyber-tsecbench must configure a concrete M05 compaction threshold"
    );
    assert_eq!(
        rt.engine_config.compaction_token_threshold,
        expected_engine_cfg.compaction_token_threshold,
        "Frontier worker NativeSubagentRuntime must inherit M05 80% compaction threshold"
    );
    assert!(
        assembled.context_hygiene.is_some(),
        "AssembledPlugins must expose M05 ContextHygienePlugin for Wave 0"
    );

    // 2. Verify `SkillLoadTool` resolves BOTH newly added AND overridden appendices from `overlay_roots`.
    let skills_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    let overlay_dir = TestTempDir::new("tsecbench-overlay-root");
    let overlay_root = overlay_dir.path().to_path_buf();
    let overlay_refs = overlay_root.join("cyber-container").join("references");
    std::fs::create_dir_all(&overlay_refs).unwrap();
    std::fs::write(
        overlay_refs.join("custom-overlay-note.md"),
        "# Custom Overlay Handbook\nNEW_OVERLAY_SENTINEL",
    )
    .unwrap();
    std::fs::write(
        overlay_refs.join("crypto-analysis.md"),
        "# Overridden Crypto Handbook\nOVERRIDDEN_OVERLAY_SENTINEL",
    )
    .unwrap();

    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![skills_root],
        overlay_roots: vec![overlay_root],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default().with_force_enable(vec!["cyber-container".to_owned()]),
    );
    let _ = m02.render_forced_skills_static_bundle(dir.path(), dir.path());
    let tools = m02.tools();
    let skill_load = tools
        .into_iter()
        .find(|t| t.spec().name == "skill_load")
        .expect("skill_load tool");
    let tctx = ToolContext::new(
        SessionId::new(),
        AgentId::from_string("w1"),
        dir.path().to_path_buf(),
    );

    let out_new = skill_load
        .execute(
            json!({"name": "cyber-container", "section": "appendix", "appendix_name": "references/custom-overlay-note.md"}),
            &tctx,
        )
        .await
        .expect("load newly added overlay appendix");
    assert!(out_new.content.contains("NEW_OVERLAY_SENTINEL"));

    let out_override = skill_load
        .execute(
            json!({"name": "cyber-container", "section": "appendix", "appendix_name": "crypto-analysis"}),
            &tctx,
        )
        .await
        .expect("load overridden overlay appendix");
    assert!(out_override.content.contains("OVERRIDDEN_OVERLAY_SENTINEL"));
}

#[tokio::test]
async fn cyber_commander_with_m15_wires_subagent_mux_isolation_and_fact_cloud() {
    let dir = TestTempDir::new("commander-m15-mux-isolation");
    let facts_dir = dir.path().join("external_facts");
    let profiles_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles");
    let overlay_path = profiles_dir.join("overlays/fact-cloud-bench-reuse.toml");
    let mut profile = load_effective_profile(
        &profiles_dir,
        None,
        Some("cyber-commander"),
        &[overlay_path],
        None,
    )
    .expect("load cyber-commander + fact-cloud-bench-reuse overlay");
    profile.plugins.config.m15_fact_cloud.facts_dir =
        Some(facts_dir.to_string_lossy().into_owned());

    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let exec_reg = Arc::new(ExecutorRegistry::new());
    let hitl = Arc::new(StdinHitlApprover);
    let mock = Arc::new(crate::mock_script::ScriptedMockLlm::from_script(
        "mock-test",
        qioqio_evals::MockScript::from_json_str(r#"{"turns":[]}"#, "inline.json")
            .expect("empty mock script"),
    ));
    let assembled = crate::wiring::assembly::assemble_plugins_and_tools_with_handles(
        &profile,
        dir.path(),
        session,
        bb,
        None,
        None,
        exec_reg,
        Some(&mock),
        None,
        Vec::new(),
        None,
        hitl,
        false,
        false,
        None,
        None,
        None,
        None,
    )
    .expect("assemble cyber-commander with M15");

    // Parent registry exposes all 6 M15 Fact Cloud tools.
    {
        let reg_guard = assembled.tool_registry.read().unwrap();
        for tool_name in [
            "fact_search",
            "fact_get",
            "fact_graph",
            "fact_record",
            "fact_revise",
            "fact_feedback",
        ] {
            assert!(
                reg_guard.get(tool_name).is_some(),
                "parent commander registry must register {tool_name}"
            );
        }
    }

    // NativeSubagentRuntime inherits isolated mux template, per-subagent M13 compressor, and M15 plugin.
    let orch = assembled
        .orchestrator
        .as_ref()
        .expect("orchestrator mounted");
    let pump = orch.build_frontier_pump();
    let rt = pump
        .runtime_options()
        .native_runtime
        .as_ref()
        .expect("native runtime mounted");
    let mux_tpl = rt
        .subagent_mux_template
        .as_ref()
        .expect("subagent_mux_template must be wired for per-subagent mux isolation");
    assert!(mux_tpl.unsandboxed_fallback);
    assert_eq!(
        mux_tpl.auto_detach.map(|d| d.max_background_jobs),
        Some(profile.sandbox.max_background_jobs)
    );
    assert!(
        rt.output_compressor.is_some(),
        "output_compressor template must be wired for per-subagent M13 isolation"
    );
    assert!(
        rt.base_plugins
            .iter()
            .any(|p| p.metadata().id == qioqio_plugins::M15_PLUGIN_ID),
        "m15_fact_cloud must be included in subagent base_plugins"
    );
}
