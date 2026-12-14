//! Integration tests for v4 domain-agnostic substrate governance:
//! - Non-destructive `SurfaceAliasOverlay` (append-only shadowing + read-time evidence recall)
//! - Deliverable content-hash idempotency + `sealed_deliverable` cell lock
//! - `(Carrier, AnalysisAspect)` exhaustion gate & orthogonal aspect activation
//! - `StepActivityMonitor` zero-variance streak & Focus soft wrap-up yield
//! - `M02` modular `imprint_files`, `synthesizer_rules`, and `SessionResume`/`ToolCallOutcome`/`ZeroVarianceStreak` triggers

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore,
    InMemoryBlackboardStore,
};
use qioqio_plugins::m02_progressive_skills::{
    ImprintCoordinatorConfig, ImprintToolOutcome, M02PolicyOptions, ProgressiveSkillsConfig,
    ProgressiveSkillsPlugin, RecencyImprintCoordinator,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FocusEscalationConfig, ProbeProgressTracker, SliceProjectionConfig, SliceProjectionInput,
    SlotGear, SlotGearController, StepActivityMonitor, StepBudgetDecision, ToolStepObservation,
    render_probe_slice_structured_with_overlays,
};
use qioqio_plugins::m14_frontier_ledger::{
    AnalysisAspect, EvidenceKind, EvidenceWriteInput, EventSliceRef, FrontierCellState,
    FrontierCellUpdate, FrontierMatrix, FrontierTrust, FrontierUpdateKind, INVOCATION_KEY_PREFIX,
    PriorInvocationRecord, ProbeDisposition, ReopenScope, SinkIngestContext, WaitCondition,
    claim_next_pool_cell_with_carriers, count_verified_deliverables,
    evaluate_aspect_exhaustion_for_cell, frontier_cell_key, ingest_frontier_sink_delta_extended,
    load_surface_alias_overlays, record_evidence,
};
use serde_json::json;

#[tokio::test]
async fn alias_overlay_is_non_destructive_shadows_old_prefix_and_recalls_lineage_evidence() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-agent");

    // Seed old and new prefixes plus a durable fact on the old prefix.
    FrontierMatrix::upsert_cell_with_trust(
        &store,
        "http://198.51.100.10:8080/api/items",
        "dataflow_and_input",
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::upsert_cell_with_trust(
        &store,
        "http://198.51.100.11:8080/api/items",
        "dataflow_and_input",
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &author,
    )
    .await
    .unwrap();
    let old_fact = record_evidence(
        &store,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::InterestingPrimitive,
            key: "service_stack_sig".to_owned(),
            target_surface: Some("http://198.51.100.10:8080/api/items".to_owned()),
            value: json!({"framework": "alpha-framework", "version": "2.1"}),
            evidence_event_id: "ev-old-1".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();

    // Register append-only overlay via Sink JSONL.
    let tmp = tempfile::tempdir().unwrap();
    let sink_path = tmp.path().join("sink.jsonl");
    std::fs::write(
        &sink_path,
        r#"{"record_kind":"alias_overlay","active_prefix":"http://198.51.100.11:8080","supersedes_prefix":"http://198.51.100.10:8080","reason":"rotated preview endpoint"}"#,
    )
    .unwrap();
    let cursors = std::sync::Mutex::new(HashMap::new());
    let rep = ingest_frontier_sink_delta_extended(
        &store,
        &sink_path,
        &cursors,
        &["dataflow_and_input"],
        Some("ev-sink-ov"),
        &author,
        SinkIngestContext::default(),
    )
    .await
    .unwrap();
    assert_eq!(rep.overlays_registered, 1);

    // 1. Old cell is preserved intact (non-destructive).
    let all_cells = FrontierMatrix::load_all(&store).await.unwrap();
    assert_eq!(all_cells.len(), 2);
    assert!(all_cells.iter().any(|c| c.surface_key.contains("198.51.100.10")));

    // 2. Scheduler claims ONLY the active prefix and skips the superseded old prefix.
    let claimed = claim_next_pool_cell_with_carriers(
        &store,
        &author,
        false,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
        &HashSet::new(),
        false,
    )
    .await
    .unwrap()
    .expect("active cell must be claimable");
    assert!(claimed.cell.surface_key.contains("198.51.100.11"));

    let second = claim_next_pool_cell_with_carriers(
        &store,
        &author,
        false,
        &HashSet::new(),
        &HashMap::new(),
        &HashMap::new(),
        &HashSet::new(),
        false,
    )
    .await
    .unwrap();
    assert!(
        second.is_none(),
        "superseded prefix cell must be shadowed in dispatch without being deleted"
    );

    // 3. Read-time slice projection recalls durable evidence from the superseded prefix onto active cell.
    let overlays = load_surface_alias_overlays(&store).await.unwrap();
    let rendered = render_probe_slice_structured_with_overlays(
        SliceProjectionInput {
            cell: &claimed.cell,
            phase: qioqio_plugins::m14_frontier_ledger::FrontierWavePhase::BreadthFirst,
            mission_context: None,
            invariants: &[],
            active_assets: &[],
            artifacts: &[],
            prior_invocations: &[],
            evidence: &[old_fact.record],
            curations: &[],
            fallback_core_facts: &[],
            iron_rules: &[],
            max_steps: 8,
            work_dir: None,
            artifacts_dir: None,
            config: SliceProjectionConfig::default(),
        },
        &[],
        &overlays,
    );
    assert!(rendered.contains("service_stack_sig"));
    assert!(rendered.contains("alpha-framework"));
}

#[tokio::test]
async fn deliverable_is_deduplicated_and_seals_cell_against_cross_surface_reopen() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-agent");

    let (cell, _) = FrontierMatrix::upsert_cell_with_trust(
        &store,
        "http://198.51.100.20/milestone_a",
        "state_and_identity",
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::record_cell_result(
        &store,
        None,
        FrontierCellUpdate {
            surface_key: cell.surface_key.clone(),
            dimension: cell.dimension.clone(),
            outcome: FrontierUpdateKind::ScopedTried,
            scope: Some("baseline_probe".to_owned()),
            scope_descriptor: None,
            disposition: ProbeDisposition::default(),
            evidence_event_id: "ev-1".to_owned(),
            linked_new_facts: Vec::new(),
            differential_signal: false,
            discovered_new_surfaces: false,
            expandable: Some(true),
            author: author.clone(),
        },
        3,
    )
    .await
    .unwrap();

    // Recording a Deliverable seals the producing cell.
    let first = record_evidence(
        &store,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::Deliverable,
            key: "milestone_a_value".to_owned(),
            target_surface: Some("http://198.51.100.20/milestone_a".to_owned()),
            value: json!("DELIVERABLE_TOKEN_1234567890ABCDEF"),
            evidence_event_id: "ev-deliv-1".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    // Duplicate submission under a different key is idempotent.
    let dup = record_evidence(
        &store,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::Deliverable,
            key: "milestone_a_duplicate".to_owned(),
            target_surface: Some("http://198.51.100.20/milestone_a".to_owned()),
            value: json!("DELIVERABLE_TOKEN_1234567890ABCDEF"),
            evidence_event_id: "ev-deliv-2".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::None,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(dup.record.key, first.record.key);
    assert_eq!(count_verified_deliverables(&store).await.unwrap(), 1);

    let cells = FrontierMatrix::load_all(&store).await.unwrap();
    assert!(cells[0].is_sealed_deliverable());
    assert!(matches!(cells[0].state, FrontierCellState::Verified { .. }));

    // A later CrossSurface primitive on the same host MUST NOT reopen the sealed deliverable cell.
    let reopen_out = record_evidence(
        &store,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::InterestingPrimitive,
            key: "pivot_cred".to_owned(),
            target_surface: Some("http://198.51.100.20/next_stage".to_owned()),
            value: json!({"role": "operator"}),
            evidence_event_id: "ev-cred-1".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::CrossSurface,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    assert!(
        reopen_out.reopened_cells.is_empty(),
        "sealed deliverable cell must never reopen on CrossSurface evidence"
    );
}

#[tokio::test]
async fn aspect_exhaustion_pauses_zero_gain_aspect_and_activates_orthogonal_aspects() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-agent");
    let surface = "local/target_module.bin";

    FrontierMatrix::upsert_cell_with_trust(
        &store,
        surface,
        "computation_and_transform",
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &author,
    )
    .await
    .unwrap();
    // Simulate 2 zero-gain ScopedTried waves.
    for wave in 1..=2 {
        FrontierMatrix::record_cell_result(
            &store,
            None,
            FrontierCellUpdate {
                surface_key: surface.to_owned(),
                dimension: "computation_and_transform".to_owned(),
                outcome: FrontierUpdateKind::ScopedTried,
                scope: Some(format!("sweep_wave_{wave}")),
                scope_descriptor: None,
                disposition: ProbeDisposition::default(),
                evidence_event_id: format!("ev-w{wave}"),
                linked_new_facts: Vec::new(),
                differential_signal: false,
                discovered_new_surfaces: false,
                expandable: Some(true),
                author: author.clone(),
            },
            5,
        )
        .await
        .unwrap();
    }
    // Persist 8 zero-delta PriorInvocationRecord entries on the carrier.
    for i in 0..8 {
        let rec = PriorInvocationRecord {
            surface_key: surface.to_owned(),
            tool_name: "exec_tool".to_owned(),
            payload_sha256: format!("{i:064x}"),
            payload_artifact_path: format!("invocations/{i:064x}"),
            exit_code: Some(0),
            is_error: false,
            output_byte_len: 32,
            output_head_slice: EventSliceRef {
                event_id: format!("ev-inv-{i}"),
                byte_len: 32,
                head_excerpt: "no match".to_owned(),
            },
            yielded_ledger_delta: false,
            recorded_at: Utc::now(),
        };
        store
            .write(BlackboardEntry::new(
                format!("{INVOCATION_KEY_PREFIX}mod-{i}"),
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                serde_json::to_value(&rec).unwrap(),
                author.clone(),
            ))
            .await
            .unwrap();
    }

    let ckey = frontier_cell_key(surface, "computation_and_transform");
    let report = evaluate_aspect_exhaustion_for_cell(&store, &ckey, None, 2, 8, &author)
        .await
        .unwrap()
        .expect("aspect exhaustion gate must trigger");
    assert_eq!(
        report.exhausted_aspect,
        AnalysisAspect::ComputationAndTransform
    );
    assert_eq!(report.zero_delta_invocations, 8);
    assert!(
        report
            .activated_orthogonal_aspects
            .contains(&AnalysisAspect::StructureAndSurface)
    );
    assert!(
        report
            .activated_orthogonal_aspects
            .contains(&AnalysisAspect::RuntimeAndTrace)
    );

    let cells = FrontierMatrix::load_all(&store).await.unwrap();
    let paused = cells.iter().find(|c| c.cell_key == ckey).unwrap();
    assert!(matches!(
        paused.wait_condition,
        WaitCondition::AwaitingOrthogonalAspect { .. }
    ));

    // Recording new Target-scoped evidence from an orthogonal aspect unlocks the paused cell.
    let unlocked = record_evidence(
        &store,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::VerifiedFact,
            key: "control_flow_semantics".to_owned(),
            target_surface: Some(surface.to_owned()),
            value: json!({"ops": 12}),
            evidence_event_id: "ev-ortho-1".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::Target,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    assert!(unlocked.reopened_cells.contains(&ckey));
}

#[test]
fn zero_variance_streak_yields_focus_slot_in_uncontested_mode() {
    let mut mon = StepActivityMonitor::new(8);
    for step in 0..6 {
        mon.record_tool_observation(ToolStepObservation::from_call_and_output(
            step,
            "exec_tool",
            &json!({"arg": format!("distinct_{step}")}),
            Some(0),
            false,
            "identical shape response payload 404",
            false,
        ));
    }
    assert_eq!(mon.snapshot().homogeneous_non_delta_streak, 6);

    let esc = FocusEscalationConfig {
        zero_variance_yield_steps: Some(4),
        focus_min_grace_steps: 16,
        ..FocusEscalationConfig::default()
    };
    let ctrl = SlotGearController::new(
        SlotGear::Focus,
        12,
        180,
        8,
        180,
        2,
        esc,
        Arc::new(ProbeProgressTracker::new()),
        None,
    );
    ctrl.set_active_carriers(1); // Uncontested single-carrier mode
    for step in 1..=4 {
        ctrl.record_tool_activity(ToolStepObservation::from_call_and_output(
            step,
            "exec_tool",
            &json!({"arg": format!("path_{step}")}),
            Some(0),
            false,
            "same length static body output",
            false,
        ));
    }
    assert_eq!(
        ctrl.evaluate_step_boundary(4),
        StepBudgetDecision::EnterWrapUp,
        "homogeneous zero-variance streak must yield Focus slot even in Uncontested mode"
    );
}

#[test]
fn real_cyber_skills_compile_modular_imprint_files_synthesizer_rules_and_new_triggers() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    let skills_dir = repo_root.join("skills");
    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![skills_dir.clone()],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default()
            .with_force_enable(vec!["cyber".to_owned(), "cyber-container".to_owned()]),
    );
    let bundle = m02.render_forced_skills_static_bundle(&repo_root, &repo_root);
    assert!(
        !bundle.synthesizer_rules.is_empty(),
        "cyber SKILL.md must provide declarative synthesizer_rules"
    );
    // Modular imprint YAML files MUST NOT bloat static_system_prefix.
    assert!(
        !bundle.prefix_block.contains("container_kb_zero_hit_expand"),
        "modular imprint YAML must stay out of static_system_prefix"
    );

    let ids: HashSet<&str> = bundle.imprints.iter().map(|r| r.spec.id.as_str()).collect();
    for expected in [
        "cyber_re_vm_whitebox_gate",
        "container_session_resume_verify",
        "container_kb_zero_hit_expand",
        "container_web_parser_quirks",
        "container_pivot_bridge_hypotheses",
    ] {
        assert!(ids.contains(expected), "missing modular imprint {expected}");
    }

    // Verify SessionResume, ToolCallOutcome (exit_code=1), and ZeroVarianceStreak triggers fire cleanly.
    let mut coord = RecencyImprintCoordinator::new(
        bundle.imprints.clone(),
        ImprintCoordinatorConfig::default(),
    );
    coord.on_session_resume();
    let resume_blocks = coord.render_for_turn(false, None);
    assert!(
        resume_blocks
            .iter()
            .any(|b| b.contains("alias_overlay") && b.contains("Resumed container session")),
        "SessionResume imprint must push container resume verification guidance"
    );

    let mut meta = BTreeMap::new();
    meta.insert("exit_code".to_owned(), json!(1));
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "bash_pty",
        arguments: &json!({"command": "rg -il \"dify\" /opt/pocs"}),
        output_content: "",
        output_metadata: &meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    let kb_blocks = coord.render_for_turn(false, None);
    assert!(
        kb_blocks
            .iter()
            .any(|b| b.contains("Local KB search returned 0 hits")),
        "ToolCallOutcome exit_code=1 on /opt/pocs must push 4-layer expansion card"
    );

    coord.observe_context("target http://10.0.0.1/index.php returned 403");
    coord.on_zero_variance_streak(5);
    let zv_blocks = coord.render_for_turn(false, None);
    assert!(
        zv_blocks
            .iter()
            .any(|b| b.contains("PHP variable-name normalization")),
        "ZeroVarianceStreak on HTTP/PHP context must push web parser quirks card"
    );
}
