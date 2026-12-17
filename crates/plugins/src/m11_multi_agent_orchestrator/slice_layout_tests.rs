use std::collections::BTreeSet;

use chrono::{Duration, Utc};
use qioqio_core::AgentId;
use serde_json::json;
use tempfile::TempDir;

use crate::m14_frontier_ledger::ShortToken;
use crate::m14_frontier_ledger::dimensions::{AnalysisAspect, WaitCondition, extract_target_host};
use crate::m14_frontier_ledger::ledger::{
    EvidenceKind, EvidenceRecord, InvariantPriority, InvariantScope, ProtocolInvariant, ReopenScope,
};
use crate::m14_frontier_ledger::matrix::{FrontierCell, FrontierCellState, FrontierTrust};
use crate::m14_frontier_ledger::policy::FrontierWavePhase;
use crate::m14_frontier_ledger::provenance::{EventSliceRef, PriorInvocationRecord};

use super::{
    ACTION_CONTRACT_SECTION_HEADER, EXECUTION_DISCIPLINE_COPY, FOCUS_SECTION_HEADER,
    MISSION_CONTEXT_SPILL_FILENAME, REFERENCE_SECTION_HEADER, UNTRUSTED_DATA_BOUNDARY_COPY,
};
use crate::m11_multi_agent_orchestrator::slice_projection::{
    SliceProjectionConfig, SliceProjectionInput, render_probe_slice_structured,
    render_probe_slice_structured_bundled,
};
use crate::m11_multi_agent_orchestrator::types::SliceLayoutConfig;

fn make_cell(surface: &str, dim: &str) -> FrontierCell {
    FrontierCell {
        cell_key: format!("frontier/cell/{surface}-{dim}"),
        surface_key: surface.to_owned(),
        dimension: dim.to_owned(),
        path_prefix: "/service".to_owned(),
        state: FrontierCellState::Uncovered,
        base_priority: 1.0,
        is_decoy_candidate: false,
        trust: FrontierTrust::Confirmed,
        consecutive_scoped_strikes: 0,
        zero_gain_streak: 0,
        circuit_broken: false,
        circuit_break_reason: None,
        last_fact_version: None,
        evidence_event_id: None,
        meta: None,
        tried_scopes: Vec::new(),
        reopen_reason: None,
        canonical_dimension: Some(AnalysisAspect::DataflowAndInput),
        intent_tags: BTreeSet::new(),
        sub_anchors: BTreeSet::new(),
        linked_evidence_ids: BTreeSet::new(),
        wait_condition: WaitCondition::None,
        priority_tier: None,
        active_boosts: Vec::new(),
        created_at_version: 1,
        reopened_at_version: 0,
        reopen_count: 0,
        closure_proof: Default::default(),
        closure_origin: Default::default(),
        closed_at_version: 0,
        last_priority_breakdown: None,
        ledger_version: 1,
        updated_at: Utc::now(),
    }
}

fn make_evidence(
    id: &str,
    key: &str,
    kind: EvidenceKind,
    surface: Option<&str>,
    payload: &str,
    spill_path: Option<&str>,
    offset_secs: i64,
) -> EvidenceRecord {
    EvidenceRecord {
        id: id.to_owned(),
        kind,
        key: key.to_owned(),
        target_surface: surface.map(str::to_owned),
        target_host: surface.and_then(extract_target_host),
        reopen_scope: ReopenScope::None,
        ledger_version: 1,
        value: json!({ "detail": payload }),
        evidence_event_id: format!("ev-log-{id}"),
        spill_path: spill_path.map(str::to_owned),
        status: "active".to_owned(),
        supersedes: Vec::new(),
        verified_by_external: false,
        provenance: None,
        author: AgentId::from_string("probe"),
        recorded_at: Utc::now() + Duration::seconds(offset_secs),
    }
}

fn make_invariant(key: &str, rule: &str, scope: InvariantScope) -> ProtocolInvariant {
    ProtocolInvariant {
        id: format!("inv-{key}"),
        key: key.to_owned(),
        rule: rule.to_owned(),
        scope,
        priority: InvariantPriority::High,
        evidence_event_id: Some("ev-inv".to_owned()),
        author: AgentId::from_string("probe"),
        updated_at: Utc::now(),
    }
}

#[test]
fn inverted_pyramid_orders_focus_before_reference_and_action_contract_at_bottom() {
    let mut cell = make_cell("http://service-alpha.local:8080/items", "dataflow_and_input");
    cell.intent_tags
        .insert(ShortToken::new("schema_parse").unwrap());
    cell.sub_anchors
        .insert(ShortToken::new("handler_v2").unwrap());
    cell.state = FrontierCellState::ReopenCandidate {
        reason: "new upstream invariant discovered".to_owned(),
        prior_scopes: BTreeSet::new(),
    };
    cell.meta = Some(json!({
        "open_unknowns": ["confirm field validation range", "verify pagination cursor"]
    }));

    let ev = vec![make_evidence(
        "ev-1",
        "fact/schema",
        EvidenceKind::VerifiedFact,
        Some("http://service-alpha.local:8080/items"),
        "json schema v2",
        Some(".qioqio/spills/ev1.log"),
        1,
    )];
    let invs = vec![make_invariant(
        "wire_header",
        "Requests require X-Protocol-Version: 2",
        InvariantScope::Global,
    )];
    let rules = vec!["Stay within assigned host boundary.".to_owned()];

    let rendered = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: Some("Verify item ingestion workflow end-to-end."),
        invariants: &invs,
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        evidence: &ev,
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &rules,
        max_steps: 8,
        work_dir: None,
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig::default(),
    });

    let pos_focus = rendered
        .find(FOCUS_SECTION_HEADER)
        .expect("missing focus: section");
    let pos_ref = rendered
        .find(REFERENCE_SECTION_HEADER)
        .expect("missing reference banner");
    let pos_action = rendered
        .find(ACTION_CONTRACT_SECTION_HEADER)
        .expect("missing action_contract: section");

    assert!(
        pos_focus < pos_ref && pos_ref < pos_action,
        "expected focus < reference < action_contract, got {pos_focus} / {pos_ref} / {pos_action}\n{rendered}"
    );
    assert!(rendered.ends_with("</frontier_probe_slice>"));

    // All focus metadata appears strictly inside the top focus block (before reference).
    let focus_slice = &rendered[pos_focus..pos_ref];
    assert!(focus_slice.contains("surface_key: http://service-alpha.local:8080/items"));
    assert!(focus_slice.contains("aspect: dataflow_and_input"));
    assert!(focus_slice.contains("intent_tags: schema_parse"));
    assert!(
        focus_slice.contains(
            "open_unknowns: confirm field validation range; verify pagination cursor"
        )
    );
    assert!(focus_slice.contains("reopen_reason: new upstream invariant discovered"));

    // Action contract appears at the bottom with execution discipline + JSON schema.
    let action_slice = &rendered[pos_action..];
    assert!(action_slice.contains(EXECUTION_DISCIPLINE_COPY));
    assert!(action_slice.contains("Return ONLY a JSON object:"));
    assert!(action_slice.contains("\"new_artifacts\":"));
}

#[test]
fn think_broadly_removed_from_all_worker_phases_and_layouts() {
    let cell = make_cell("http://service-beta.local/api", "control_and_state");
    let sib = make_cell("http://service-beta.local/api", "dataflow_and_input");

    for phase in [
        FrontierWavePhase::BreadthFirst,
        FrontierWavePhase::DeepeningRecall,
    ] {
        for inverted in [true, false] {
            for bundled in [&[][..], std::slice::from_ref(&sib)] {
                let rendered = render_probe_slice_structured_bundled(
                    SliceProjectionInput {
                        cell: &cell,
                        phase,
                        mission_context: Some("Inspect service-beta endpoints."),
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
                        active_sibling_slots: Vec::new(),
                        config: SliceProjectionConfig {
                            inverted_pyramid_layout: inverted,
                            ..SliceProjectionConfig::default()
                        },
                    },
                    bundled,
                );
                assert!(
                    !rendered.to_ascii_lowercase().contains("think broadly"),
                    "rendered worker slice must never contain 'think broadly':\n{rendered}"
                );
            }
        }
    }
}

#[test]
fn max_expanded_evidence_items_expands_top_n_and_emits_compact_pointers_for_rest() {
    let mut cell = make_cell("http://service-gamma.local/v1", "dataflow_and_input");
    cell.linked_evidence_ids.insert("ev-01".to_owned());
    cell.linked_evidence_ids.insert("ev-02".to_owned());

    // Construct 10 evidence items with descending relevance / recency.
    let mut evidence = Vec::new();
    for i in 1..=10usize {
        let surface = if i <= 4 {
            "http://service-gamma.local/v1"
        } else {
            "http://service-other.local/v2"
        };
        let kind = if i % 2 == 0 {
            EvidenceKind::InterestingPrimitive
        } else {
            EvidenceKind::VerifiedFact
        };
        evidence.push(make_evidence(
            &format!("ev-{i:02}"),
            &format!("fact/item_{i:02}"),
            kind,
            Some(surface),
            &format!("EXPANDED_PAYLOAD_MARKER_{i:02}_BODY"),
            Some(&format!(".qioqio/spills/item_{i:02}.log")),
            (20 - i as i64) * 10,
        ));
    }

    let capped = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: None,
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        evidence: &evidence,
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 6,
        work_dir: None,
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig {
            max_expanded_evidence_items: Some(4),
            ..SliceProjectionConfig::default()
        },
    });

    // Top 4 items are expanded with full payload markers.
    for i in 1..=4 {
        assert!(
            capped.contains(&format!("EXPANDED_PAYLOAD_MARKER_{i:02}_BODY")),
            "top item {i} must be expanded:\n{capped}"
        );
    }

    // Remaining 6 items are NOT expanded; instead emitted as single-line pointers.
    for i in 5..=10 {
        assert!(
            !capped.contains(&format!("EXPANDED_PAYLOAD_MARKER_{i:02}_BODY")),
            "overflow item {i} must NOT be expanded:\n{capped}"
        );
        let kind_str = if i % 2 == 0 {
            "interesting_primitive"
        } else {
            "verified_fact"
        };
        let expected_ptr = format!(
            "  - ev-{i:02} | {kind_str} | http://service-other.local/v2 | .qioqio/spills/item_{i:02}.log"
        );
        assert!(
            capped.contains(&expected_ptr),
            "missing compact pointer `{expected_ptr}`:\n{capped}"
        );
    }

    // Backward compat: `max_expanded_evidence_items: None` expands all 10 items.
    let uncapped = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: None,
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        evidence: &evidence,
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 6,
        work_dir: None,
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig::default(),
    });
    for i in 1..=10 {
        assert!(
            uncapped.contains(&format!("EXPANDED_PAYLOAD_MARKER_{i:02}_BODY")),
            "default None cap must preserve full expansion for item {i}"
        );
    }
}

#[test]
fn max_mission_digest_chars_spills_full_mission_and_projects_digest_with_path() {
    let art_tmp = TempDir::new().unwrap();
    let work_tmp = TempDir::new().unwrap();
    let cell = make_cell("http://service-delta.local/run", "computation_and_transform");

    let mut mission = String::from("HEAD_MISSION_MARKER: verify pipeline output contract.\n");
    for idx in 0..80 {
        mission.push_str(&format!(
            "detail_line_{idx:02}: structured context clause padding to exceed digest threshold cleanly.\n"
        ));
    }
    mission.push_str("TAIL_MISSION_MARKER: final verification clause.");
    let expected_full = mission.trim();

    // 1. Spills to artifacts_dir when configured and prompt exceeds max_mission_digest_chars.
    let rendered = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: Some(&mission),
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        evidence: &[],
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 8,
        work_dir: Some(work_tmp.path()),
        artifacts_dir: Some(art_tmp.path()),
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig {
            max_mission_digest_chars: Some(512),
            ..SliceProjectionConfig::default()
        },
    });

    let spill_file = art_tmp.path().join(MISSION_CONTEXT_SPILL_FILENAME);
    assert!(spill_file.exists(), "expected mission spill file at {}", spill_file.display());
    assert_eq!(
        std::fs::read_to_string(&spill_file).unwrap(),
        expected_full,
        "spilled file must preserve full mission prompt verbatim"
    );
    assert!(rendered.contains("mission_digest"));
    assert!(rendered.contains("HEAD_MISSION_MARKER"));
    assert!(
        rendered.contains(&format!("full_path={}", spill_file.display())),
        "digest must include exact full_path pointer:\n{rendered}"
    );
    assert!(
        !rendered.contains("TAIL_MISSION_MARKER"),
        "tail beyond digest cap must not be inlined:\n{rendered}"
    );

    // 2. Falls back to work_dir when artifacts_dir is None.
    let rendered_work = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: Some(&mission),
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        evidence: &[],
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 8,
        work_dir: Some(work_tmp.path()),
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig {
            max_mission_digest_chars: Some(512),
            ..SliceProjectionConfig::default()
        },
    });
    let work_spill = work_tmp.path().join(MISSION_CONTEXT_SPILL_FILENAME);
    assert!(work_spill.exists());
    assert_eq!(std::fs::read_to_string(&work_spill).unwrap(), expected_full);
    assert!(rendered_work.contains(&work_spill.display().to_string()));

    // 3. Backward compat: when max_mission_digest_chars is None, full mission prompt stays verbatim.
    let no_spill_tmp = TempDir::new().unwrap();
    let rendered_full = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: Some(&mission),
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        evidence: &[],
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 8,
        work_dir: None,
        artifacts_dir: Some(no_spill_tmp.path()),
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig::default(),
    });
    assert!(rendered_full.contains("mission_context (authoritative task goal & verification contract):"));
    assert!(rendered_full.contains("TAIL_MISSION_MARKER"));
    assert!(!no_spill_tmp.path().join(MISSION_CONTEXT_SPILL_FILENAME).exists());
}

#[test]
fn tight_16kb_slice_budget_preserves_exempt_focus_pinned_sections_and_json_schema() {
    let art_tmp = TempDir::new().unwrap();
    let mut cell = make_cell("http://service-omega.local:9000/dispatch", "state_and_identity");
    cell.intent_tags
        .insert(ShortToken::new("lease_renewal").unwrap());
    cell.reopen_reason = Some("new credential scope recorded".to_owned());

    let mut huge_mission = String::from("MISSION_START_MARKER\n");
    for i in 0..240 {
        huge_mission.push_str(&format!(
            "mission_clause_{i:03}: comprehensive specification text for verification pipeline.\n"
        ));
    }

    let mut evidence = vec![
        make_evidence(
            "deliv-1",
            "deliverable/alpha",
            EvidenceKind::Deliverable,
            Some("http://service-omega.local:9000/dispatch"),
            "PINNED_DELIVERABLE_ALPHA",
            None,
            100,
        ),
        make_evidence(
            "deliv-2",
            "deliverable/beta",
            EvidenceKind::Deliverable,
            Some("http://service-omega.local:9000/dispatch"),
            "PINNED_DELIVERABLE_BETA",
            None,
            99,
        ),
    ];
    for i in 0..40 {
        evidence.push(make_evidence(
            &format!("ev-{i:02}"),
            &format!("fact/bulk_{i:02}"),
            EvidenceKind::VerifiedFact,
            Some("http://service-omega.local:9000/dispatch"),
            &format!("bulk_evidence_{i:02}_{}", "z".repeat(280)),
            Some(&format!(".qioqio/spills/bulk_{i:02}.log")),
            i as i64,
        ));
    }

    let invariants: Vec<ProtocolInvariant> = (1..=6)
        .map(|i| {
            make_invariant(
                &format!("inv_rule_{i}"),
                &format!("Strict protocol invariant #{i}"),
                InvariantScope::Global,
            )
        })
        .collect();
    let iron_rules: Vec<String> = (1..=5)
        .map(|i| format!("EXEMPT_IRON_RULE_{i}: preserve boundary"))
        .collect();

    for (digest_cap, expand_cap) in [(Some(4_096), Some(4)), (None, None)] {
        let rendered = render_probe_slice_structured(SliceProjectionInput {
            cell: &cell,
            phase: FrontierWavePhase::BreadthFirst,
            mission_context: Some(&huge_mission),
            invariants: &invariants,
            active_assets: &[],
            artifacts: &[],
            prior_invocations: &[],
            evidence: &evidence,
            curations: &[],
            fallback_core_facts: &[],
            iron_rules: &iron_rules,
            max_steps: 8,
            work_dir: None,
            artifacts_dir: Some(art_tmp.path()),
            active_sibling_slots: Vec::new(),
            config: SliceProjectionConfig {
                max_slice_bytes: 16_384,
                max_mission_digest_chars: digest_cap,
                max_expanded_evidence_items: expand_cap,
                ..SliceProjectionConfig::default()
            },
        });

        assert!(
            rendered.len() <= 16_384,
            "slice exceeded 16KB budget ({} bytes) for digest={digest_cap:?} expand={expand_cap:?}",
            rendered.len()
        );
        // Focus header un-truncated.
        assert!(rendered.contains(FOCUS_SECTION_HEADER));
        assert!(rendered.contains("surface_key: http://service-omega.local:9000/dispatch"));
        assert!(rendered.contains("intent_tags: lease_renewal"));
        assert!(rendered.contains("reopen_reason: new credential scope recorded"));
        // Pinned deliverables, protocol invariants, and iron rules preserved intact.
        assert!(rendered.contains("PINNED_DELIVERABLE_ALPHA"));
        assert!(rendered.contains("PINNED_DELIVERABLE_BETA"));
        for i in 1..=6 {
            assert!(
                rendered.contains(&format!("inv_rule_{i}")),
                "missing inv_rule_{i} under 16KB cap"
            );
        }
        for i in 1..=5 {
            assert!(
                rendered.contains(&format!("EXEMPT_IRON_RULE_{i}")),
                "missing EXEMPT_IRON_RULE_{i} under 16KB cap"
            );
        }
        // Bottom action contract + JSON output schema un-truncated.
        assert!(rendered.contains(ACTION_CONTRACT_SECTION_HEADER));
        assert!(rendered.contains(EXECUTION_DISCIPLINE_COPY));
        assert!(rendered.contains("Return ONLY a JSON object:"));
        assert!(rendered.contains("\"new_artifacts\":"));
        assert!(rendered.ends_with("</frontier_probe_slice>"));
    }
}

#[test]
fn prior_invocations_render_compact_single_line_conclusion_and_payload_path() {
    let cell = make_cell("http://service-eps.local/check", "dataflow_and_input");
    let prior = vec![PriorInvocationRecord {
        surface_key: "http://service-eps.local/check".to_owned(),
        tool_name: "run_probe".to_owned(),
        payload_sha256: "deadbeef".to_owned(),
        payload_artifact_path: "invocations/deadbeef".to_owned(),
        exit_code: Some(0),
        is_error: false,
        output_byte_len: 2048,
        output_head_slice: EventSliceRef {
            event_id: "ev-prior-1".to_owned(),
            byte_len: 120,
            head_excerpt: "status=200 ok concise conclusion\nsecond noisy line\nthird raw line"
                .to_owned(),
        },
        yielded_ledger_delta: true,
        recorded_at: Utc::now(),
    }];

    let rendered = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: None,
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &prior,
        evidence: &[],
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 6,
        work_dir: None,
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig::default(),
    });

    assert!(rendered.contains("status=200 ok concise conclusion"));
    assert!(rendered.contains("payload=$QIOQIO_ARTIFACTS_DIR/invocations/deadbeef"));
    assert!(
        !rendered.contains("second noisy line"),
        "inverted-pyramid prior_invocations must project only the compact conclusion line:\n{rendered}"
    );
}

#[test]
fn slice_layout_config_defaults_and_domain_agnostic_copy_audit() {
    let cfg: SliceLayoutConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(cfg, SliceLayoutConfig::default());
    assert_eq!(cfg.max_expanded_evidence_items, None);
    assert_eq!(cfg.max_mission_digest_chars, None);
    assert!(cfg.inverted_pyramid_layout);

    let proj = SliceProjectionConfig::default().with_layout(SliceLayoutConfig {
        max_expanded_evidence_items: Some(4),
        max_mission_digest_chars: Some(4_096),
        inverted_pyramid_layout: true,
    });
    assert_eq!(proj.max_expanded_evidence_items, Some(4));
    assert_eq!(proj.max_mission_digest_chars, Some(4_096));
    assert!(proj.inverted_pyramid_layout);

    let cell = make_cell("http://service-audit.local/item", "dataflow_and_input");
    let rendered = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: None,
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
        active_sibling_slots: Vec::new(),
        config: proj,
    });

    let corpus = format!(
        "{FOCUS_SECTION_HEADER}\n{REFERENCE_SECTION_HEADER}\n{ACTION_CONTRACT_SECTION_HEADER}\n{EXECUTION_DISCIPLINE_COPY}\n{rendered}"
    )
    .to_ascii_lowercase();
    for forbidden in [
        "think broadly",
        "ctf",
        "flag{",
        "exploit",
        "sqli",
        "xss",
        "ffuf",
        "nmap",
        "sqlmap",
        "burp",
    ] {
        assert!(
            !corpus.contains(forbidden),
            "domain-specific or banned phrase `{forbidden}` leaked into slice layout copy"
        );
    }
}

#[test]
fn mission_anchors_lifted_untruncated_above_reference_without_duplication() {
    let dir = tempfile::tempdir().unwrap();
    let cell = make_cell("http://198.51.100.10:8080/api", "state_and_identity");
    let tail_entity = "CANONICAL_ANCHOR_TAIL_TOKEN_42";
    let anchor_body = format!("{} {tail_entity}", "Core task constraint. ".repeat(40));
    let long_background = "Verbose multi-round background note. ".repeat(120);
    let mission_prompt = format!(
        "Intro line\n\n<mission_anchors>\n{anchor_body}\n</mission_anchors>\n\n{long_background}"
    );

    let rendered = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: Some(&mission_prompt),
        invariants: &[],
        active_assets: &[],
        artifacts: &[],
        prior_invocations: &[],
        evidence: &[],
        curations: &[],
        fallback_core_facts: &[],
        iron_rules: &[],
        max_steps: 6,
        work_dir: Some(dir.path()),
        artifacts_dir: Some(dir.path()),
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig {
            max_slice_bytes: 6_000,
            max_mission_digest_chars: Some(256),
            inverted_pyramid_layout: true,
            ..SliceProjectionConfig::default()
        },
    });

    let focus_pos = rendered.find(FOCUS_SECTION_HEADER).expect("focus header");
    let anchor_pos = rendered
        .find("<mission_anchors immutable=\"true\">")
        .expect("lifted mission_anchors block");
    let ref_pos = rendered
        .find(REFERENCE_SECTION_HEADER)
        .expect("reference header");
    assert!(
        focus_pos < anchor_pos && anchor_pos < ref_pos,
        "mission_anchors must be pinned between focus: and reference:\n{rendered}"
    );
    assert!(
        rendered.contains(tail_entity),
        "mission_anchors must NOT be truncated even when max_mission_digest_chars is small:\n{rendered}"
    );
    assert_eq!(
        rendered.matches(tail_entity).count(),
        1,
        "lifted mission_anchors must NOT be duplicated in mission_digest:\n{rendered}"
    );
    // Spilled mission_context.md on disk still preserves the full original prompt verbatim.
    let spilled = std::fs::read_to_string(dir.path().join(MISSION_CONTEXT_SPILL_FILENAME))
        .expect("spilled mission_context.md");
    assert_eq!(spilled, mission_prompt.trim());
}

#[test]
fn action_contract_emits_untrusted_data_boundary_and_focus_header_renders_sibling_slots() {
    let cell = make_cell("http://service-peer.local:8080/items", "state_and_identity");
    let rendered = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: None,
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
        active_sibling_slots: vec![
            "(http://service-peer.local:8080/items, dataflow_and_input)".to_owned(),
            "(http://service-peer.local:8080/health, structure_and_surface)".to_owned(),
        ],
        config: SliceProjectionConfig::default(),
    });

    assert!(
        rendered.contains(UNTRUSTED_DATA_BOUNDARY_COPY),
        "action_contract must include untrusted-data boundary notice:\n{rendered}"
    );
    assert!(
        rendered.contains(
            "active_sibling_slots (in-flight — DO NOT duplicate): (http://service-peer.local:8080/items, dataflow_and_input), (http://service-peer.local:8080/health, structure_and_surface)"
        ),
        "focus header must render active_sibling_slots when non-empty:\n{rendered}"
    );

    // Legacy non-inverted layout also includes untrusted-data notice and omits empty sibling line.
    let legacy = render_probe_slice_structured(SliceProjectionInput {
        cell: &cell,
        phase: FrontierWavePhase::BreadthFirst,
        mission_context: None,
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
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig {
            inverted_pyramid_layout: false,
            ..SliceProjectionConfig::default()
        },
    });
    assert!(legacy.contains(UNTRUSTED_DATA_BOUNDARY_COPY));
    assert!(!legacy.contains("active_sibling_slots"));
}
