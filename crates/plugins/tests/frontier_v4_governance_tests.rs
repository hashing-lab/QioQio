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
            active_sibling_slots: Vec::new(),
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
            closure_proof: Default::default(),
            untested_gap: None,
            deviation: None,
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
                closure_proof: Default::default(),
                untested_gap: None,
                deviation: None,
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
            .with_force_enable(vec!["cyber".to_owned(), "cyber-playbooks".to_owned()]),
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

#[tokio::test]
async fn anti_false_disproof_guards_hard_close_retire_and_bounded_reopen() {
    use qioqio_plugins::m14_frontier_ledger::{
        ClosureProofKind, MAX_CELL_REOPENS, PriorityTier, ReopenCellSpec, current_ledger_version,
        reopen_frontier_cells_versioned, retire_frontier_cells_versioned_with_guard,
    };

    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("probe-1");
    let synth = AgentId::from_string("synthesizer");

    let (cell, _) = FrontierMatrix::upsert_canonical_cell(
        &store,
        "http://198.51.100.50:8080/svc",
        "computation_and_transform",
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();

    // 1. With anti-false-disproof ON, unproven HardClosed (default BoundedSample) downgrades to
    //    ScopedTried(expandable=true) and preserves untruncated untested_gap.
    let long_gap = format!("untested_alternate_order_{}", "segment_".repeat(80));
    let guarded = FrontierMatrix::record_cell_result_with_guard(
        &store,
        None,
        FrontierCellUpdate::new(
            &cell.surface_key,
            &cell.dimension,
            FrontierUpdateKind::HardClosed,
            "ev-1",
            author.clone(),
        )
        .with_scope("subset_a")
        .with_expandable(false)
        .with_untested_gap(long_gap.clone()),
        5,
        true,
    )
    .await
    .unwrap();
    assert!(guarded.rejected_unproven_hard_close);
    assert!(matches!(
        guarded.cell.state,
        FrontierCellState::ScopedTried {
            expandable: true,
            ..
        }
    ));
    assert_eq!(
        guarded.cell.tried_scopes[0].untested_gap.as_deref(),
        Some(long_gap.as_str())
    );

    // 2. Guarded retire_cells soft-demotes BoundedSample to PriorityTier::Deferred instead of HardClosed.
    let snap1 = current_ledger_version(&store).await.unwrap();
    let ret_rep = retire_frontier_cells_versioned_with_guard(
        &store,
        &cell.surface_key,
        Some(&cell.dimension),
        Some(snap1),
        "ev-ret-1",
        ClosureProofKind::BoundedSample,
        true,
        &synth,
    )
    .await
    .unwrap();
    assert_eq!(ret_rep.retired, 0);
    assert_eq!(ret_rep.soft_demoted, 1);
    let after_demote = FrontierMatrix::get_cell(&store, &cell.surface_key, &cell.dimension)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_demote.priority_tier, Some(PriorityTier::Deferred));
    assert!(!matches!(after_demote.state, FrontierCellState::HardClosed { .. }));

    // 3. Reopen requires non-overlapping required_new_scope and caps at MAX_CELL_REOPENS (2).
    let snap2 = current_ledger_version(&store).await.unwrap();
    let dup_reopen = reopen_frontier_cells_versioned(
        &store,
        &[ReopenCellSpec {
            surface: cell.surface_key.clone(),
            dimension: Some(cell.dimension.clone()),
            required_new_scope: "subset_a".to_owned(),
            reason: "duplicate scope must be rejected".to_owned(),
            linked_evidence_ids: Vec::new(),
            handoff: None,
            origin_consultant: None,
            resolved_origin: None,
        }],
        snap2,
        &synth,
    )
    .await
    .unwrap();
    assert_eq!(dup_reopen.applied, 0);
    assert_eq!(dup_reopen.skipped_noop, 1);

    for i in 1..=MAX_CELL_REOPENS {
        let snap_i = current_ledger_version(&store).await.unwrap();
        let rep = reopen_frontier_cells_versioned(
            &store,
            &[ReopenCellSpec {
                surface: cell.surface_key.clone(),
                dimension: Some(cell.dimension.clone()),
                required_new_scope: format!("gap_scope_{i}"),
                reason: format!("audit gap #{i}"),
                linked_evidence_ids: Vec::new(),
                handoff: None,
                origin_consultant: None,
                resolved_origin: None,
            }],
            snap_i,
            &synth,
        )
        .await
        .unwrap();
        assert_eq!(rep.applied, 1);
        // Transition back to ScopedTried so next reopen can be tested.
        FrontierMatrix::record_cell_result_with_guard(
            &store,
            None,
            FrontierCellUpdate::new(
                &cell.surface_key,
                &cell.dimension,
                FrontierUpdateKind::ScopedTried,
                format!("ev-reopen-{i}"),
                author.clone(),
            )
            .with_scope(format!("gap_scope_{i}")),
            5,
            true,
        )
        .await
        .unwrap();
    }

    // Reopen #3 exceeds MAX_CELL_REOPENS and is deterministically blocked.
    let snap_cap = current_ledger_version(&store).await.unwrap();
    let over_cap = reopen_frontier_cells_versioned(
        &store,
        &[ReopenCellSpec {
            surface: cell.surface_key.clone(),
            dimension: Some(cell.dimension.clone()),
            required_new_scope: "gap_scope_3".to_owned(),
            reason: "should exceed cap".to_owned(),
            linked_evidence_ids: Vec::new(),
            handoff: None,
            origin_consultant: None,
            resolved_origin: None,
        }],
        snap_cap,
        &synth,
    )
    .await
    .unwrap();
    assert_eq!(over_cap.applied, 0);
    assert_eq!(over_cap.skipped_protected, 1);

    // 4. With toggle OFF (enforce_anti_false_disproof = false), baseline HardClosed works immediately.
    let (cell_off, _) = FrontierMatrix::upsert_canonical_cell(
        &store,
        "http://198.51.100.50:8080/off",
        "computation_and_transform",
        1.0,
        FrontierTrust::Confirmed,
        None,
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap()
    .unwrap();
    let unguarded = FrontierMatrix::record_cell_result_with_guard(
        &store,
        None,
        FrontierCellUpdate::new(
            &cell_off.surface_key,
            &cell_off.dimension,
            FrontierUpdateKind::HardClosed,
            "ev-off",
            author,
        ),
        5,
        false,
    )
    .await
    .unwrap();
    assert!(!unguarded.rejected_unproven_hard_close);
    assert!(matches!(
        unguarded.cell.state,
        FrontierCellState::HardClosed { .. }
    ));
}

#[test]
fn slot_gear_adaptive_headroom_scales_with_model_latency_and_sigusr1_epoch_is_scoped() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;
    use qioqio_plugins::m11_multi_agent_orchestrator::{
        FocusEscalationConfig, ProbeProgressTracker, SlotGear, SlotGearController,
        StepBudgetDecision,
    };

    let epoch = Arc::new(AtomicU64::new(0));
    let ctrl_fast = SlotGearController::new(
        SlotGear::Focus,
        48,
        900,
        0,
        0,
        0,
        FocusEscalationConfig::default(),
        Arc::new(ProbeProgressTracker::new()),
        None,
    )
    .with_external_wrapup_epoch(Some(Arc::clone(&epoch)));

    // Before any LLM calls are recorded, synthetic headroom stays 0.
    assert_eq!(ctrl_fast.adaptive_wrap_headroom_secs(), 0);
    assert_eq!(ctrl_fast.evaluate_step_boundary(1), StepBudgetDecision::Continue);

    // Fast model (~10s/step) clamps to MIN_ADAPTIVE_WRAP_HEADROOM_SECS (45s).
    for _ in 0..4 {
        ctrl_fast.record_llm_call_duration(Duration::from_secs(10));
    }
    assert_eq!(ctrl_fast.adaptive_wrap_headroom_secs(), 45);

    // Slow reasoning model (~70s/step) reserves ~175s headroom (capped at min(240, wall/3)).
    let ctrl_slow = SlotGearController::new(
        SlotGear::Focus,
        48,
        900,
        0,
        0,
        0,
        FocusEscalationConfig::default(),
        Arc::new(ProbeProgressTracker::new()),
        None,
    )
    .with_external_wrapup_epoch(Some(Arc::clone(&epoch)));
    for d in [40, 60, 70, 72, 68] {
        ctrl_slow.record_llm_call_duration(Duration::from_secs(d));
    }
    let slow_headroom = ctrl_slow.adaptive_wrap_headroom_secs();
    assert!(
        (165..=190).contains(&slow_headroom),
        "slow model headroom should track ~2.5x P80 (~175s), got {slow_headroom}"
    );

    // External SIGUSR1 bumps epoch 0 -> 1: existing slots enter WrapUp immediately.
    epoch.fetch_add(1, Ordering::SeqCst);
    assert!(ctrl_fast.external_wrapup_requested());
    assert_eq!(ctrl_fast.evaluate_step_boundary(2), StepBudgetDecision::EnterWrapUp);
    assert!(ctrl_fast.in_wrapup());

    // Subsequent slot dispatched after breakthrough extension snapshots epoch=1 and runs freely.
    let ctrl_next = SlotGearController::new(
        SlotGear::Focus,
        48,
        900,
        0,
        0,
        0,
        FocusEscalationConfig::default(),
        Arc::new(ProbeProgressTracker::new()),
        None,
    )
    .with_external_wrapup_epoch(Some(Arc::clone(&epoch)));
    assert!(!ctrl_next.external_wrapup_requested());
    assert_eq!(ctrl_next.evaluate_step_boundary(1), StepBudgetDecision::Continue);
    epoch.fetch_add(1, Ordering::SeqCst);
    assert_eq!(ctrl_next.evaluate_step_boundary(2), StepBudgetDecision::EnterWrapUp);
}

#[tokio::test]
async fn frontier_sink_live_evidence_populates_recorded_evidence_logs() {
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;
    use qioqio_plugins::m14_frontier_ledger::sink::{
        SinkIngestContext, ingest_frontier_sink_delta_extended,
    };

    let tmp = tempfile::TempDir::new().unwrap();
    let sink_path = tmp.path().join("frontier_sink.jsonl");
    std::fs::write(
        &sink_path,
        concat!(
            "{\"record_kind\":\"evidence\",\"key\":\"timing/side_channel\",\"kind\":\"interesting_primitive\",\"target\":\"tcp://127.0.0.1:1337\",\"value\":{\"delay_s\":7.37}}\n",
            "{\"record_kind\":\"evidence\",\"key\":\"probe/charset\",\"kind\":\"verified_fact\",\"target\":\"tcp://127.0.0.1:1337\",\"value\":{\"allowed\":18}}\n"
        ),
    )
    .unwrap();

    let store = InMemoryBlackboardStore::new();
    let cursors = StdMutex::new(HashMap::new());
    let rep = ingest_frontier_sink_delta_extended(
        &store,
        &sink_path,
        &cursors,
        &["dataflow_and_input"],
        Some("call-live-1"),
        &AgentId::from_string("worker-1"),
        SinkIngestContext::default(),
    )
    .await
    .unwrap();

    assert_eq!(rep.evidence_recorded, 2);
    assert_eq!(rep.primitives_recorded, 1);
    assert_eq!(rep.recorded_evidence_logs.len(), 2);
    assert!(
        rep.recorded_evidence_logs
            .iter()
            .any(|l| l.contains("+interesting_primitive [timing/side_channel]")),
        "missing live interesting_primitive log line: {:?}",
        rep.recorded_evidence_logs
    );
}
