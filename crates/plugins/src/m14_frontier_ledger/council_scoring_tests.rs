use std::collections::BTreeMap;

use qioqio_core::{AgentId, InMemoryBlackboardStore};
use serde_json::json;

use super::*;
use crate::m14_frontier_ledger::dimensions::current_ledger_version;
use crate::m14_frontier_ledger::ledger::{
    EvidenceKind, EvidenceWriteInput, ReopenScope, record_evidence,
};

fn sample_seats() -> Vec<CouncilSeatMeta> {
    vec![
        CouncilSeatMeta::new("council-1", "glm-5.4", "premise_loop_auditor"),
        CouncilSeatMeta::new("council-2", "deepseek-flash", "clean_room_constructor"),
    ]
}

fn ok_round_outcome(seat: &CouncilSeatMeta) -> CouncilRoundSeatOutcome {
    CouncilRoundSeatOutcome {
        seat: seat.clone(),
        ok: true,
        latency_ms: 4200,
        output_chars: 1800,
        input_tokens: 3200,
        output_tokens: 600,
        cached_tokens: 400,
        error_kind: None,
    }
}

#[test]
fn resolve_consultant_ref_handles_label_model_role_composite_and_unknown_safely() {
    let seats = sample_seats();
    assert_eq!(
        resolve_consultant_ref("council-1", &seats).map(|s| s.seat_id.as_str()),
        Some("council-1")
    );
    assert_eq!(
        resolve_consultant_ref("COUNCIL-2", &seats).map(|s| s.seat_id.as_str()),
        Some("council-2")
    );
    assert_eq!(
        resolve_consultant_ref("glm-5.4@premise_loop_auditor", &seats)
            .map(|s| s.seat_id.as_str()),
        Some("council-1")
    );
    assert_eq!(
        resolve_consultant_ref("deepseek-flash", &seats).map(|s| s.seat_id.as_str()),
        Some("council-2")
    );
    assert_eq!(
        resolve_consultant_ref("clean_room_constructor", &seats).map(|s| s.seat_id.as_str()),
        Some("council-2")
    );
    assert_eq!(
        resolve_consultant_ref("council-1 (glm-5.4)", &seats).map(|s| s.seat_id.as_str()),
        Some("council-1")
    );
    assert_eq!(resolve_consultant_ref("lead", &seats), None);
    assert_eq!(resolve_consultant_ref("none", &seats), None);
    assert_eq!(resolve_consultant_ref("", &seats), None);
    assert_eq!(resolve_consultant_ref("nonexistent-model", &seats), None);

    // Duplicate models across seats must NOT match ambiguously by bare model name.
    let dup_seats = vec![
        CouncilSeatMeta::new("council-1", "glm-5.4", "premise_loop_auditor"),
        CouncilSeatMeta::new("council-2", "glm-5.4", "clean_room_constructor"),
    ];
    assert_eq!(resolve_consultant_ref("glm-5.4", &dup_seats), None);
    assert_eq!(
        resolve_consultant_ref("council-2", &dup_seats).map(|s| s.seat_id.as_str()),
        Some("council-2")
    );
}

#[test]
fn cold_start_and_env_error_stay_insufficient_data_without_false_penalty() {
    let seats = sample_seats();
    let mut board = CouncilScoreboard::default();
    let r1 = board.record_council_round(&[ok_round_outcome(&seats[0])]);
    let mut adopted = BTreeMap::new();
    adopted.insert(seats[0].seat_key.clone(), 1);
    board.record_lead_adjudication(r1, &seats, &adopted, &[]);

    let s = &board.seats[&seats[0].seat_key];
    assert_eq!(s.status, ScoreStatus::InsufficientData);
    assert_eq!(s.net_score, None);
    assert_eq!(s.yield_rate_pct, None);

    // Transient EnvError does not score or consume attribution_id.
    let origin = ConsultantOrigin::from_seat(&seats[0], r1, "svc/a");
    assert!(board.record_worker_outcome(
        &origin,
        &WorkerOutcomeAttribution {
            surface: "svc/a".to_owned(),
            facts_added: 0,
            has_gain: false,
            breakthrough: false,
            elapsed_secs: 45.0,
            env_error: true,
        },
    ));
    let s2 = &board.seats[&seats[0].seat_key];
    assert_eq!(s2.status, ScoreStatus::InsufficientData);
    assert_eq!(s2.env_error_slices, 1);
    assert_eq!(s2.executed_slices, 0);
    assert_eq!(s2.misdirection_slices, 0);
    assert_eq!(s2.net_score, None);

    // Retry with same attribution_id succeeds and gets scored normally.
    assert!(board.record_worker_outcome(
        &origin,
        &WorkerOutcomeAttribution {
            surface: "svc/a".to_owned(),
            facts_added: 2,
            has_gain: true,
            breakthrough: true,
            elapsed_secs: 30.0,
            env_error: false,
        },
    ));
    let s3 = &board.seats[&seats[0].seat_key];
    assert_eq!(s3.status, ScoreStatus::Scored);
    assert_eq!(s3.executed_slices, 1);
    assert_eq!(s3.net_score, Some(85.0));
}

#[test]
fn scoring_formula_matches_calibration_table_and_clamps() {
    // 1. Orthogonal explorer: 3 adopted, 3 exec, 2 yield, 1 breakthrough, 1 fast 20s miss -> +64.0
    let mut s = CouncilSeatScore::from_meta(&sample_seats()[1]);
    s.rounds_ok = 3;
    s.adopted_ops = 3;
    s.executed_slices = 3;
    s.yield_slices = 2;
    s.breakthrough_slices = 1;
    s.misdirection_slices = 1;
    s.misdirection_secs = 20.0;
    s.recompute();
    assert_eq!(s.status, ScoreStatus::Scored);
    assert_eq!(s.yield_rate_pct, Some(66.7));
    assert_eq!(s.misdirection_penalty, 6.0);
    assert_eq!(s.net_score, Some(64.0));

    // 2. Rabbit-hole misdirector: 2 adopted, 2 exec, 0 yield, 240s misdirection -> -17.0
    let mut bad = CouncilSeatScore::from_meta(&sample_seats()[0]);
    bad.rounds_ok = 2;
    bad.adopted_ops = 2;
    bad.executed_slices = 2;
    bad.misdirection_slices = 2;
    bad.misdirection_secs = 240.0;
    bad.recompute();
    assert_eq!(bad.status, ScoreStatus::Scored);
    assert_eq!(bad.misdirection_penalty, 32.0);
    assert_eq!(bad.net_score, Some(-17.0));

    // 3. Hallucinating consultant (blocked by Lead, 0 executed) -> -30.0
    let mut hall = CouncilSeatScore::from_meta(&sample_seats()[0]);
    hall.rounds_ok = 2;
    hall.rejected_contradicts_evidence = 2;
    hall.recompute();
    assert_eq!(hall.status, ScoreStatus::Scored);
    assert_eq!(hall.net_score, Some(-30.0));

    // 4. Pure duplicate noise (0 adopted, 3 duplicate rejections) -> -15.0
    let mut dup = CouncilSeatScore::from_meta(&sample_seats()[0]);
    dup.rounds_ok = 3;
    dup.rejected_duplicate = 3;
    dup.recompute();
    assert_eq!(dup.status, ScoreStatus::Scored);
    assert_eq!(dup.net_score, Some(-15.0));
}

#[test]
fn worker_outcome_attribution_is_idempotent_by_attribution_id() {
    let seats = sample_seats();
    let mut board = CouncilScoreboard::default();
    let r1 = board.record_council_round(&[ok_round_outcome(&seats[1])]);
    let origin = ConsultantOrigin::from_seat(&seats[1], r1, "bin::blob");
    let out = WorkerOutcomeAttribution {
        surface: "bin::blob".to_owned(),
        facts_added: 1,
        has_gain: true,
        breakthrough: false,
        elapsed_secs: 18.0,
        env_error: false,
    };
    assert!(board.record_worker_outcome(&origin, &out));
    assert!(!board.record_worker_outcome(&origin, &out));
    assert_eq!(board.seats[&seats[1].seat_key].executed_slices, 1);
    assert_eq!(board.seats[&seats[1].seat_key].facts_added_total, 1);
}

#[tokio::test]
async fn scoreboard_roundtrips_blackboard_without_bumping_ledger_version() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-council");
    let seats = sample_seats();

    let v_before = current_ledger_version(&store).await.unwrap();
    let mut board = load_council_scoreboard(&store).await.unwrap();
    let r1 = board.record_council_round(&[
        ok_round_outcome(&seats[0]),
        ok_round_outcome(&seats[1]),
    ]);
    let mut adopted = BTreeMap::new();
    adopted.insert(seats[1].seat_key.clone(), 2);
    board.record_lead_adjudication(
        r1,
        &seats,
        &adopted,
        &[
            CouncilAdjudicationOp {
                seat: "council-1".to_owned(),
                verdict: CouncilVerdict::RejectedContradictsEvidence,
                reason: Some("contradicts observed invariant".to_owned()),
            },
            CouncilAdjudicationOp {
                seat: "council-2".to_owned(),
                verdict: CouncilVerdict::Adopted,
                reason: Some("adopted composite model".to_owned()),
            },
        ],
    );
    save_council_scoreboard(&store, &board, &author)
        .await
        .unwrap();

    let v_after = current_ledger_version(&store).await.unwrap();
    assert_eq!(
        v_before, v_after,
        "saving council_scoreboard must NOT bump ledger_version"
    );

    let loaded = load_council_scoreboard(&store).await.unwrap();
    assert_eq!(loaded.total_rounds, 1);
    assert_eq!(loaded.seats[&seats[1].seat_key].adopted_ops, 2);
    assert_eq!(
        loaded.seats[&seats[0].seat_key].rejected_contradicts_evidence,
        1
    );

    // Verify has_slot_breakthrough_evidence detects fresh InterestingPrimitive after pre_v.
    record_evidence(
        &store,
        None,
        false,
        EvidenceWriteInput {
            kind: EvidenceKind::InterestingPrimitive,
            key: "bt/slot_hit".to_owned(),
            target_surface: Some("local://work/target_bin".to_owned()),
            value: json!({"verified": true}),
            evidence_event_id: "ev-slot-99".to_owned(),
            spill_path: None,
            supersedes: Vec::new(),
            reopen_scope: ReopenScope::CrossSurface,
            author: author.clone(),
        },
    )
    .await
    .unwrap();
    assert!(
        has_slot_breakthrough_evidence(&store, v_after, "ev-slot-99", "local://work/target_bin")
            .await
            .unwrap()
    );
    assert!(
        !has_slot_breakthrough_evidence(&store, 999, "ev-slot-99", "local://work/target_bin")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn upsert_meta_merge_and_curation_preserve_origin_consultant() {
    use crate::m14_frontier_ledger::curation::{
        MergeCellSpec, ReopenCellSpec, ReprioritizeCellSpec, merge_frontier_cells_versioned,
        reopen_frontier_cells_versioned, reprioritize_frontier_cells_versioned,
    };
    use crate::m14_frontier_ledger::dimensions::WaitCondition;
    use crate::m14_frontier_ledger::matrix::{
        FrontierCellUpdate, FrontierMatrix, FrontierTrust, FrontierUpdateKind,
    };
    use crate::m14_frontier_ledger::policy::PriorityTier;

    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("test-merge-meta");
    let seat = CouncilSeatMeta::new("council-2", "deepseek-flash", "clean_room_constructor");
    let origin = ConsultantOrigin::from_seat(&seat, 1, "local://work/target_bin");

    // 1. Seed a cell with pre-existing meta (origin_host), then re-upsert with origin_consultant.
    FrontierMatrix::upsert_canonical_cell_with_tier(
        &store,
        "http://10.0.0.8/api",
        "computation_and_transform",
        PriorityTier::Normal.base_score(),
        Some(PriorityTier::Normal),
        FrontierTrust::Confirmed,
        Some("ev-init"),
        Some(json!({"origin_host": "10.0.0.8"})),
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    FrontierMatrix::upsert_canonical_cell_with_tier(
        &store,
        "http://10.0.0.8/api",
        "computation_and_transform",
        PriorityTier::High.base_score(),
        Some(PriorityTier::High),
        FrontierTrust::Confirmed,
        Some("ev-council"),
        Some(json!({ ORIGIN_CONSULTANT_META_KEY: &origin })),
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    let merged_cell = FrontierMatrix::get_cell(&store, "http://10.0.0.8/api", "computation_and_transform")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(merged_cell.origin_consultant(), Some(origin.clone()));
    assert_eq!(
        merged_cell
            .meta
            .as_ref()
            .and_then(|m| m.get("origin_host"))
            .and_then(|v| v.as_str()),
        Some("10.0.0.8"),
        "existing meta keys must survive merge when adding origin_consultant"
    );

    // 2. Reprioritize High/Critical & Reopen propagate resolved_origin; alias merge migrates it.
    FrontierMatrix::upsert_canonical_cell_with_tier(
        &store,
        "http://10.0.0.8/alias_dest",
        "computation_and_transform",
        PriorityTier::Normal.base_score(),
        Some(PriorityTier::Normal),
        FrontierTrust::Confirmed,
        Some("ev-dest"),
        None,
        &[],
        WaitCondition::None,
        &author,
    )
    .await
    .unwrap();
    let snap = current_ledger_version(&store).await.unwrap();
    let merge_rep = merge_frontier_cells_versioned(
        &store,
        &[MergeCellSpec {
            from_surface: "http://10.0.0.8/api".to_owned(),
            into_surface: "http://10.0.0.8/alias_dest".to_owned(),
            dimension: Some("computation_and_transform".to_owned()),
            reason: "alias consolidation".to_owned(),
        }],
        snap,
        &author,
    )
    .await
    .unwrap();
    assert_eq!(merge_rep.applied, 1);
    let dest_after =
        FrontierMatrix::get_cell(&store, "http://10.0.0.8/alias_dest", "computation_and_transform")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        dest_after.origin_consultant(),
        Some(origin.clone()),
        "merge must migrate origin_consultant to destination cell"
    );

    // Reopen stamps resolved_origin cleanly.
    FrontierMatrix::record_cell_result(
        &store,
        None,
        FrontierCellUpdate::new(
            "http://10.0.0.8/alias_dest",
            "computation_and_transform",
            FrontierUpdateKind::ScopedTried,
            "ev-try-1",
            author.clone(),
        )
        .with_scope("scope_a"),
        3,
    )
    .await
    .unwrap();
    let origin2 = ConsultantOrigin::from_seat(&sample_seats()[0], 2, "http://10.0.0.8/alias_dest");
    let snap2 = current_ledger_version(&store).await.unwrap();
    let reopen_rep = reopen_frontier_cells_versioned(
        &store,
        &[ReopenCellSpec {
            surface: "http://10.0.0.8/alias_dest".to_owned(),
            dimension: Some("computation_and_transform".to_owned()),
            required_new_scope: "scope_b_orthogonal".to_owned(),
            reason: "council reopen".to_owned(),
            linked_evidence_ids: Vec::new(),
            handoff: None,
            origin_consultant: Some("council-1".to_owned()),
            resolved_origin: Some(origin2.clone()),
        }],
        snap2,
        &author,
    )
    .await
    .unwrap();
    assert_eq!(reopen_rep.applied, 1);
    let reopened =
        FrontierMatrix::get_cell(&store, "http://10.0.0.8/alias_dest", "computation_and_transform")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(reopened.origin_consultant(), Some(origin2.clone()));

    // Reprioritize Critical updates resolved_origin.
    let origin3 = ConsultantOrigin::from_seat(&seat, 3, "http://10.0.0.8/alias_dest");
    let snap3 = current_ledger_version(&store).await.unwrap();
    let reprio_rep = reprioritize_frontier_cells_versioned(
        &store,
        &[ReprioritizeCellSpec {
            surface: "http://10.0.0.8/alias_dest".to_owned(),
            dimension: Some("computation_and_transform".to_owned()),
            priority_tier: PriorityTier::Critical,
            reason: "council promote".to_owned(),
            handoff: None,
            origin_consultant: Some("council-2".to_owned()),
            resolved_origin: Some(origin3.clone()),
        }],
        snap3,
        &author,
    )
    .await
    .unwrap();
    assert_eq!(reprio_rep.applied, 1);
    let promoted =
        FrontierMatrix::get_cell(&store, "http://10.0.0.8/alias_dest", "computation_and_transform")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(promoted.origin_consultant(), Some(origin3));
}
