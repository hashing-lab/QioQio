//! Targeted tests verifying `cyber` scenario unification, legacy `pentest-ctf` alias
//! compatibility, zero-KV-cache `switch_scenario("cyber")`, `<harness_hud>` + `harness_status`
//! frontier progress exposure, and `ui_iocraft` single-line bottom HUD `[cyber]` + `frontier`.

use std::sync::{Arc, RwLock};

use qioqio_cli::interactive::slash::{SlashCommand, parse_slash_command};
use qioqio_cli::policy::{
    HarnessStatusTool, HarnessTelemetryCollector, RuntimePolicyPlugin, ScenarioSwitchController,
    SwitchScenarioTool, format_harness_hud_tag, scenario_short_badge,
};
use qioqio_cli::ui_core::{SandboxBadge, UiViewSnapshot, WorkMode};
use qioqio_cli::ui_iocraft::hud::render_hud_bar;
use qioqio_cli::ui_iocraft::theme::render_element_to_plain;
use qioqio_core::{
    AgentId, BlackboardStore, EventLog, InMemoryBlackboardStore, InMemoryEventLog, SessionId, Tool,
    ToolContext, ToolRegistry,
};
use qioqio_plugins::m04_state_blackboard::{
    FrontierCellUpdate, FrontierMatrix, FrontierUpdateKind,
};
use qioqio_plugins::m10_safety_guard::FailClosedHitlApprover;
use qioqio_profiles::{CANONICAL_SCENARIOS, CliOverrides, normalize_scenario_name};
use serde_json::json;

use crate::TempDir;

#[test]
fn cyber_scenario_loads_with_all_frontier_modules_and_aliases() {
    assert!(CANONICAL_SCENARIOS.contains(&"cyber"));
    assert_eq!(normalize_scenario_name("pentest-ctf"), "cyber");
    assert_eq!(normalize_scenario_name("ctf"), "cyber");
    assert_eq!(normalize_scenario_name("pentest"), "cyber");
    assert_eq!(normalize_scenario_name("cyber"), "cyber");

    let profiles_dir = qioqio_cli::wiring::resolve_profiles_dir(None);
    let cyber = qioqio_cli::wiring::load_effective_profile(
        &profiles_dir,
        None,
        Some("cyber"),
        &[],
        Some(&CliOverrides::default()),
    )
    .expect("load cyber profile");

    assert_eq!(cyber.scenario.id, "cyber");
    let enabled = cyber.plugins.effective_enabled();
    for expected in [
        "m01_exact_search",
        "m02_progressive_skills",
        "m04_state_blackboard",
        "m05_context_hygiene",
        "m06_sandbox_isolation",
        "m07_deterministic_verifier",
        "m09_model_router",
        "m10_safety_guard",
        "m11_multi_agent_orchestrator",
        "m13_output_compressor",
    ] {
        assert!(
            enabled.iter().any(|id| id == expected),
            "cyber.toml must enable {expected}, got {enabled:?}"
        );
    }

    let cfg = &cyber.plugins.config;
    assert_eq!(cfg.m02_progressive_skills.force_enable, vec!["cyber"]);
    assert!(cfg.m02_progressive_skills.quarantine_workspace_skills);
    assert!(cfg.m04_state_blackboard.enable_frontier_matrix);
    assert_eq!(cfg.m04_state_blackboard.circuit_breaker_strikes, 3);
    assert!(cfg.m04_state_blackboard.enable_lease_invalidation);
    assert!(cfg.m07_deterministic_verifier.enforce_frontier_completeness);
    assert!(cfg.m11_multi_agent_orchestrator.enable_frontier_pump);
    assert!(cfg.m13_output_compressor.enable_http_dom_strip);

    // Backward-compatible aliases all load `cyber.toml`.
    for alias in ["pentest-ctf", "ctf", "pentest"] {
        let loaded = qioqio_cli::wiring::load_effective_profile(
            &profiles_dir,
            None,
            Some(alias),
            &[],
            Some(&CliOverrides::default()),
        )
        .expect("load cyber via alias");
        assert_eq!(loaded.scenario.id, "cyber", "alias '{alias}' must resolve to cyber");
    }

    assert_eq!(scenario_short_badge("cyber"), Some("[cyber]"));
    assert_eq!(scenario_short_badge("pentest-ctf"), Some("[cyber]"));
    assert_eq!(
        parse_slash_command("/scenario cyber").unwrap(),
        Some(SlashCommand::Scenario(Some("cyber".to_owned())))
    );
}

#[tokio::test]
async fn switch_scenario_cyber_and_hud_frontier_telemetry_exposure() {
    let ws = TempDir::new("cyber_hud");
    let profiles_dir = qioqio_cli::wiring::resolve_profiles_dir(None);
    let mut minimal = qioqio_cli::wiring::load_effective_profile(
        &profiles_dir,
        None,
        Some("minimal"),
        &[],
        Some(&CliOverrides::default()),
    )
    .expect("load minimal");
    minimal.model.static_system_prefix = Some("IMMUTABLE_PREFIX_CHECK".to_owned());

    let sid = SessionId::new();
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let tool_reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let runtime_policy = Arc::new(RuntimePolicyPlugin::new(minimal.clone()));
    let telemetry = Arc::new(HarnessTelemetryCollector::new(
        minimal,
        ws.path().to_path_buf(),
        sid.clone(),
        Arc::clone(&tool_reg),
        Arc::clone(&bb),
        Arc::clone(&log),
        None,
        runtime_policy.active_masks(),
    ));
    let hitl = Arc::new(FailClosedHitlApprover);
    let controller = Arc::new(ScenarioSwitchController::new(
        Arc::clone(&runtime_policy),
        Arc::clone(&telemetry),
        hitl,
    ));
    let switch_tool = SwitchScenarioTool::new(Arc::clone(&controller));
    let tctx = ToolContext::new(sid.clone(), AgentId::from_string("main"), ws.path().to_path_buf());

    // 1. Switch minimal -> cyber via `switch_scenario("cyber")` preserving static_system_prefix.
    let res = switch_tool
        .execute(
            json!({ "scenario": "cyber", "reason": "authorized pentest assessment" }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!res.is_error, "switch_scenario('cyber') failed: {}", res.content);
    let parsed: serde_json::Value = serde_json::from_str(&res.content).unwrap();
    assert_eq!(parsed["switched"], true);
    assert_eq!(parsed["to"], "cyber");
    assert_eq!(parsed["sandbox_mode"], "strict");
    assert_eq!(
        runtime_policy
            .profile_snapshot()
            .model
            .static_system_prefix
            .as_deref(),
        Some("IMMUTABLE_PREFIX_CHECK"),
        "switch_scenario must never mutate static_system_prefix"
    );

    // Alias `pentest-ctf` is also accepted and maps cleanly to already-active `cyber`.
    let alias_res = switch_tool
        .execute(
            json!({ "scenario": "pentest-ctf", "reason": "legacy alias check" }),
            &tctx,
        )
        .await
        .unwrap();
    assert!(!alias_res.is_error, "legacy alias failed: {}", alias_res.content);
    let alias_val: serde_json::Value = serde_json::from_str(&alias_res.content).unwrap();
    assert_eq!(alias_val["scenario"], "cyber");
    assert_eq!(alias_val["switched"], false);

    // 2. Seed FrontierMatrix with 5 cells (2 covered, 3 uncovered) -> verify `<harness_hud>`
    //    and `harness_status` expose `frontier: 2/5`.
    let author = AgentId::from_string("main");
    for (surf, dim) in [
        ("POST /api/export", "auth:role_a"),
        ("POST /api/export", "auth:role_b"),
        ("GET /api/orders", "idor"),
        ("POST /api/transfer", "race"),
        ("GET /api/profile", "sqli"),
    ] {
        FrontierMatrix::upsert_cell(bb.as_ref(), surf, dim, 1.0, false, &author)
            .await
            .unwrap();
    }
    FrontierMatrix::record_cell_result(
        bb.as_ref(),
        None,
        FrontierCellUpdate {
            surface_key: "POST /api/export".to_owned(),
            dimension: "auth:role_a".to_owned(),
            outcome: FrontierUpdateKind::Verified,
            scope: None,
            evidence_event_id: "ev-1".to_owned(),
            linked_new_facts: Vec::new(),
            notes: None,
            author: author.clone(),
        },
        3,
    )
    .await
    .unwrap();
    FrontierMatrix::record_cell_result(
        bb.as_ref(),
        None,
        FrontierCellUpdate {
            surface_key: "GET /api/orders".to_owned(),
            dimension: "idor".to_owned(),
            outcome: FrontierUpdateKind::HardClosed,
            scope: None,
            evidence_event_id: "ev-2".to_owned(),
            linked_new_facts: Vec::new(),
            notes: None,
            author: author.clone(),
        },
        3,
    )
    .await
    .unwrap();

    let snap = telemetry.collect(None).await;
    assert_eq!(snap.modules.scenario, "cyber");
    assert_eq!(snap.modules.frontier.as_deref(), Some("2/5"));
    let fp = snap
        .modules
        .frontier_progress
        .as_ref()
        .expect("frontier_progress present");
    assert_eq!((fp.covered, fp.total), (2, 5));

    let hud_tag = format_harness_hud_tag(&snap);
    assert!(hud_tag.contains("scenario=\"cyber\""), "{hud_tag}");
    assert!(hud_tag.contains("frontier=\"2/5\""), "{hud_tag}");

    let status_tool = HarnessStatusTool::new(Arc::clone(&telemetry));
    let status_out = status_tool
        .execute(json!({ "section": "modules" }), &tctx)
        .await
        .unwrap();
    assert!(!status_out.is_error);
    let status_json: serde_json::Value = serde_json::from_str(&status_out.content).unwrap();
    assert_eq!(status_json["modules"]["scenario"], "cyber");
    assert_eq!(status_json["modules"]["frontier"], "2/5");
    assert_eq!(status_json["modules"]["frontier_progress"]["covered"], 2);
    assert_eq!(status_json["modules"]["frontier_progress"]["total"], 5);

    // 3. Verify `ui_iocraft` single-line bottom HUD displays `[cyber]` + `frontier: 2/5`.
    let view = UiViewSnapshot {
        scenario_id: "cyber".to_owned(),
        work_mode: WorkMode::Act,
        sandbox_badge: SandboxBadge::Strict,
        model_id: "claude-sonnet-4".to_owned(),
        context_usage_pct: Some(24.0),
        frontier_progress: Some((2, 5)),
        ..UiViewSnapshot::default()
    };
    let mut hud_el = render_hud_bar(&view, 130);
    let rendered = render_element_to_plain(&mut hud_el, 130);
    assert!(
        rendered.contains("[cyber]"),
        "bottom HUD must render [cyber] badge: {rendered}"
    );
    assert!(
        rendered.contains("frontier: 2/5"),
        "bottom HUD must render frontier: 2/5 progress: {rendered}"
    );
}
