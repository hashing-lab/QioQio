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
        for real_world_tool in ["apply_patch", "hashline_edit", "schedule", "code_mode", "tool_search"] {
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
        "apply_patch",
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
        "audited_rg",
        "skill_load",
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
        14,
        "lean cyber-tsecbench M14 toolset (zero M04/free-text tools)"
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
