use qioqio_core::{AgentId, InMemoryBlackboardStore};

use super::*;

#[tokio::test]
async fn carrier_brief_merges_incrementally_and_enforces_section_and_size_bounds() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("probe-1");

    let first = merge_carrier_brief_delta(
        &store,
        "http://198.51.100.10:8080/api/v1",
        &CarrierBriefDelta {
            objective_state: Some("Service responds on port 8080; investigating auth layer".into()),
            add_verified_premises: vec![
                "TLS disabled on 8080".into(),
                "Health endpoint returns JSON".into(),
            ],
            add_disproved_boundaries: vec!["Anonymous admin write returns 403".into()],
            set_next_entry_hypothesis: vec!["Check session token refresh route".into()],
            remove_premises: Vec::new(),
        },
        &author,
    )
    .await
    .unwrap()
    .expect("brief created");

    assert_eq!(first.carrier_key, "198.51.100.10:8080");
    assert_eq!(first.verified_premises.len(), 2);
    assert!(first.ledger_version >= 1);

    // Second update removes an old premise, adds 6 new ones (capped at 5), and replaces next hypothesis.
    let second = merge_carrier_brief_delta(
        &store,
        "198.51.100.10:8080",
        &CarrierBriefDelta {
            objective_state: None,
            add_verified_premises: vec![
                "p1".into(),
                "p2".into(),
                "p3".into(),
                "p4".into(),
                "p5".into(),
                "p6".into(),
            ],
            add_disproved_boundaries: vec![
                "b1".into(),
                "b2".into(),
                "b3".into(),
                "b4".into(),
                "b5".into(),
                "b6".into(),
            ],
            set_next_entry_hypothesis: vec!["h1".into(), "h2".into(), "h3".into()],
            remove_premises: vec!["TLS disabled".into()],
        },
        &author,
    )
    .await
    .unwrap()
    .expect("brief updated");

    assert_eq!(second.objective_state, first.objective_state);
    assert_eq!(second.verified_premises, vec!["p2", "p3", "p4", "p5", "p6"]);
    assert_eq!(
        second.disproved_boundaries,
        vec!["b2", "b3", "b4", "b5", "b6"]
    );
    assert_eq!(second.next_entry_hypothesis, vec!["h2", "h3"]);
    assert!(second.ledger_version > first.ledger_version);

    let loaded = load_carrier_brief(&store, "http://198.51.100.10:8080/other")
        .await
        .unwrap()
        .expect("brief loaded by matching host");
    assert_eq!(loaded.carrier_key, "198.51.100.10:8080");
    let rendered = format_carrier_brief_lines(&loaded).join("\n");
    assert!(rendered.len() <= MAX_CARRIER_BRIEF_CHARS);
    assert!(rendered.contains("objective:"));
    assert!(rendered.contains("disproved_boundaries:"));
}

#[tokio::test]
async fn carrier_brief_empty_delta_is_noop() {
    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("probe-1");
    let res = merge_carrier_brief_delta(&store, "198.51.100.20:80", &CarrierBriefDelta::default(), &author)
        .await
        .unwrap();
    assert!(res.is_none());
}

#[tokio::test]
async fn carrier_brief_projects_into_reference_section_not_focus_header() {
    use crate::m11_multi_agent_orchestrator::{
        SliceProjectionConfig, SliceProjectionInput, render_probe_slice_structured_with_brief,
    };
    use crate::m14_frontier_ledger::{
        FrontierMatrix, FrontierTrust, FrontierWavePhase, WaitCondition,
    };

    let store = InMemoryBlackboardStore::new();
    let author = AgentId::from_string("probe-1");
    let (cell, _) = FrontierMatrix::upsert_canonical_cell(
        &store,
        "http://198.51.100.10:8080/api",
        "state_and_identity",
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
    let brief = CarrierBrief {
        carrier_key: "198.51.100.10:8080".to_owned(),
        objective_state: "Auth endpoint identified; checking token validation".to_owned(),
        verified_premises: vec!["JSON API v2".to_owned()],
        disproved_boundaries: vec!["Default demo credentials rejected".to_owned()],
        next_entry_hypothesis: vec!["Inspect session refresh header".to_owned()],
        ledger_version: 4,
        updated_at: Utc::now(),
    };

    let rendered = render_probe_slice_structured_with_brief(
        SliceProjectionInput {
            cell: &cell,
            phase: FrontierWavePhase::BreadthFirst,
            mission_context: Some("Assess target service"),
            invariants: &[],
            active_assets: &[],
            artifacts: &[],
            prior_invocations: &[],
            evidence: &[],
            curations: &[],
            fallback_core_facts: &[],
            iron_rules: &[],
            max_steps: 6,
            work_dir: None,
            artifacts_dir: None,
            config: SliceProjectionConfig::default(),
        },
        &[],
        &[],
        None,
        Some(&brief),
    );
    let (focus_part, ref_part) = rendered
        .split_once(crate::m11_multi_agent_orchestrator::REFERENCE_SECTION_HEADER)
        .expect("inverted pyramid sections present");
    assert!(
        !focus_part.contains("carrier_brief"),
        "carrier_brief must not bloat focus header"
    );
    assert!(ref_part.contains("carrier_brief (bounded cross-wave working memory"));
    assert!(ref_part.contains("Auth endpoint identified; checking token validation"));
    assert!(ref_part.contains("Default demo credentials rejected"));
}
