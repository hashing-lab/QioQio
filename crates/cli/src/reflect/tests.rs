use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, CoreResult, EventEnvelope, EventId, EventPayload, ExecutorKind, FinishReason,
    LlmProvider, LlmRequest, LlmResponse, TokenUsage, ToolCallId, ToolOutput,
};
use qioqio_plugins::m02_progressive_skills::{
    ImprintPriority, ImprintTriggerSpec, M02PolicyOptions, ProgressiveSkillsConfig,
    ProgressiveSkillsPlugin, SkillImprintSpec, load_compiled_imprints_with_overlays,
};
use serde_json::json;

use super::actor::{ReflectRunConfig, run_async_reflection};
use super::apply::apply_reflection_proposals;
use super::digest::{
    build_corpus_digest, render_kb_gaps_md, render_reusable_assets_md,
    render_tuning_recommendations_md,
};
use super::imprint_sim::{
    CorpusEpisodeSpec, SimGateVerdict, compare_sim_reports, load_corpus_episodes, simulate_corpus,
};
use super::proposals::{
    ImprintOverlayProposal, ProposalKind, ReflectionProposalBundle, ResourceGapProposal,
    ReusableNoteProposal, ValidationOptions, lint_anti_overfit, parse_proposal_kinds,
    validate_proposal_bundle, validate_proposal_bundle_with_options,
};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TestTempDir {
    root: PathBuf,
}

impl TestTempDir {
    fn new(label: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "qioqio-reflect-test-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn tool_output_with_exit(content: &str, exit_code: i32, is_error: bool) -> ToolOutput {
    let mut metadata = BTreeMap::new();
    metadata.insert("exit_code".to_owned(), json!(exit_code));
    ToolOutput {
        content: content.to_owned(),
        is_error,
        metadata,
        offloaded_path: None,
    }
}

fn write_events_jsonl(path: &Path, payloads: Vec<EventPayload>) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut parent_id: Option<EventId> = None;
    let mut lines = Vec::new();
    for payload in payloads {
        let env = EventEnvelope::new(
            parent_id.clone(),
            AgentId::from("worker"),
            ExecutorKind::Native,
            payload,
        );
        parent_id = Some(env.id.clone());
        lines.push(serde_json::to_string(&env).unwrap());
    }
    std::fs::write(path, lines.join("\n") + "\n").unwrap();
}

fn create_sample_builtin_skill(builtin_root: &Path) {
    let skill_dir = builtin_root.join("alpha-skill");
    let imprints_dir = skill_dir.join("imprints");
    std::fs::create_dir_all(&imprints_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: alpha-skill\ndescription: General diagnostic workflow\nimprint_files:\n  - imprints/search-zero-hit.yaml\n---\n# Alpha\nBase guidance.\n",
    )
    .unwrap();
    std::fs::write(
        imprints_dir.join("search-zero-hit.yaml"),
        r#"imprints:
  - id: search-zero-hit
    priority: high
    decay_turns: 1
    cooldown_turns: 6
    max_fires_per_session: 2
    suppress_on_ledger_delta: false
    trigger:
      kind: tool_call_outcome
      tool_names: [bash_pty]
      args_regex: "(?i)\\brg\\b"
      exit_codes: [1]
      empty_output: true
    body: |
      Expand search keywords when an indexed grep returns empty output.
"#,
    )
    .unwrap();
}

fn search_zero_hit_events_exit_0() -> Vec<EventPayload> {
    vec![
        EventPayload::UserInput {
            content: "Locate template parser references".to_owned(),
            metadata: Default::default(),
        },
        EventPayload::ToolCall {
            call_id: ToolCallId::from("c1"),
            tool_name: "bash_pty".to_owned(),
            arguments: json!({"command": "rg -i 'rare_token' /opt/kb"}),
        },
        EventPayload::ToolResult {
            call_id: ToolCallId::from("c1"),
            tool_name: "bash_pty".to_owned(),
            output: tool_output_with_exit("", 0, false),
            duration_ms: 12,
        },
        EventPayload::ToolCall {
            call_id: ToolCallId::from("c2"),
            tool_name: "bash_pty".to_owned(),
            arguments: json!({"command": "echo done"}),
        },
        EventPayload::ToolResult {
            call_id: ToolCallId::from("c2"),
            tool_name: "bash_pty".to_owned(),
            output: tool_output_with_exit("ok", 0, false),
            duration_ms: 5,
        },
    ]
}

fn unrelated_python_events() -> Vec<EventPayload> {
    vec![
        EventPayload::UserInput {
            content: "Run unit test suite".to_owned(),
            metadata: Default::default(),
        },
        EventPayload::ToolCall {
            call_id: ToolCallId::from("u1"),
            tool_name: "bash_pty".to_owned(),
            arguments: json!({"command": "python3 -m unittest"}),
        },
        EventPayload::ToolResult {
            call_id: ToolCallId::from("u1"),
            tool_name: "bash_pty".to_owned(),
            output: tool_output_with_exit("OK", 0, false),
            duration_ms: 15,
        },
    ]
}

#[test]
fn imprint_sim_catches_missed_recall_and_blocks_cross_domain_fp() {
    let tmp = TestTempDir::new("sim");
    let builtin = tmp.path().join("builtin");
    create_sample_builtin_skill(&builtin);

    let ep_hit_path = tmp.path().join("corpus/ep_search/events.jsonl");
    let ep_clean_path = tmp.path().join("corpus/ep_clean/events.jsonl");
    write_events_jsonl(&ep_hit_path, search_zero_hit_events_exit_0());
    write_events_jsonl(&ep_clean_path, unrelated_python_events());

    let episodes = vec![
        CorpusEpisodeSpec {
            id: "ep_search".to_owned(),
            events_path: ep_hit_path.clone(),
            tags: vec!["search".to_owned()],
            is_resumed: false,
            expected_imprints: vec!["search-zero-hit".to_owned()],
            forbidden_imprints: vec![],
        },
        CorpusEpisodeSpec {
            id: "ep_clean".to_owned(),
            events_path: ep_clean_path,
            tags: vec!["unit".to_owned()],
            is_resumed: false,
            expected_imprints: vec![],
            forbidden_imprints: vec!["search-zero-hit".to_owned()],
        },
    ];

    // Baseline only matches exit_codes: [1], so exit_code 0 empty-output misses!
    let base = simulate_corpus(
        &episodes,
        std::slice::from_ref(&builtin),
        &[],
        &["alpha-skill".to_owned()],
    )
    .unwrap();
    assert_eq!(base.total_expected_checks, 1);
    assert_eq!(base.total_expected_hits, 0);
    assert_eq!(base.total_forbidden_hits, 0);

    // Candidate 1: tight isolated overlay adding exit_code 0 -> recall 0 -> 1, FP stays 0 -> Pass!
    let good_overlay = tmp.path().join("overlay_good");
    std::fs::create_dir_all(good_overlay.join("alpha-skill/imprints")).unwrap();
    std::fs::write(
        good_overlay.join("alpha-skill/imprints/search-zero-hit.yaml"),
        r#"id: search-zero-hit
priority: high
decay_turns: 1
cooldown_turns: 6
max_fires_per_session: 2
suppress_on_ledger_delta: false
trigger:
  kind: tool_call_outcome
  tool_names: [bash_pty]
  args_regex: "(?i)\\brg\\b"
  exit_codes: [0, 1]
  empty_output: true
body: |
  Expand search keywords when an indexed grep returns empty output.
"#,
    )
    .unwrap();
    let good = simulate_corpus(
        &episodes,
        std::slice::from_ref(&builtin),
        &[good_overlay],
        &["alpha-skill".to_owned()],
    )
    .unwrap();
    assert_eq!(good.total_expected_hits, 1);
    assert_eq!(good.total_forbidden_hits, 0);
    assert_eq!(
        compare_sim_reports(&base, &good).verdict,
        SimGateVerdict::Pass
    );

    // Candidate 2: overly broad overlay -> fires on forbidden episode -> RegressedForbiddenFp!
    let bad_overlay = tmp.path().join("overlay_bad");
    std::fs::create_dir_all(bad_overlay.join("alpha-skill/imprints")).unwrap();
    std::fs::write(
        bad_overlay.join("alpha-skill/imprints/search-zero-hit.yaml"),
        r#"id: search-zero-hit
priority: high
decay_turns: 1
cooldown_turns: 6
max_fires_per_session: 2
suppress_on_ledger_delta: false
trigger:
  kind: tool_call_outcome
  tool_names: [bash_pty]
  args_regex: ".*"
  exit_codes: [0, 1]
  empty_output: false
body: |
  Overbroad trigger.
"#,
    )
    .unwrap();
    let bad = simulate_corpus(
        &episodes,
        &[builtin],
        &[bad_overlay],
        &["alpha-skill".to_owned()],
    )
    .unwrap();
    assert_eq!(bad.total_forbidden_hits, 1);
    assert_eq!(
        compare_sim_reports(&base, &bad).verdict,
        SimGateVerdict::RegressedForbiddenFp
    );

    // Also verify single-file .jsonl corpus loading works directly.
    let single = load_corpus_episodes(&ep_hit_path).unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].id, "ep_search");
}

#[test]
fn digest_consolidates_zero_hit_kb_gaps_reusable_assets_and_telemetry() {
    let tmp = TestTempDir::new("digest");
    let builtin = tmp.path().join("builtin");
    create_sample_builtin_skill(&builtin);

    let chal_dir = tmp.path().join("corpus/task-alpha");
    let round_dir = chal_dir.join("round-1");
    let events_path = round_dir.join("session/events.jsonl");
    write_events_jsonl(&events_path, search_zero_hit_events_exit_0());

    let cold_rc = "x".repeat(6400);
    std::fs::write(
        round_dir.join("llm_trace.jsonl"),
        format!(
            "{}\n{}\n",
            json!({
                "role": "worker",
                "duration_ms": 2500,
                "request": {"messages": [{"role": "user", "content": "start"}]},
                "response": {"reasoning_content": cold_rc},
            }),
            json!({
                "role": "frontier_synthesizer",
                "duration_ms": 21000,
                "request": {"messages": [{"role": "user", "content": "synth"}]},
                "response": {"reasoning_content": "plan"},
            }),
        ),
    )
    .unwrap();
    std::fs::write(
        round_dir.join("stderr.log"),
        "reasoning_phase_salvaged tier=enforce trigger=\"s2_repeat_spin\" spin_score=0.72\nunregistered tool call: missing_tool\n",
    )
    .unwrap();
    std::fs::create_dir_all(chal_dir.join("replay_bundle")).unwrap();
    std::fs::write(
        chal_dir.join("replay_bundle/offline_playbook.md"),
        "# Verified Runbook\n1. Inspect parser\n2. Validate fix\n",
    )
    .unwrap();
    std::fs::write(
        chal_dir.join("replay_bundle/replay_solve.py"),
        "#!/usr/bin/env python3\nprint('reusable replay')\n",
    )
    .unwrap();

    let episodes = load_corpus_episodes(&tmp.path().join("corpus")).unwrap();
    assert_eq!(episodes.len(), 1);
    let sim = simulate_corpus(&episodes, &[builtin], &[], &["alpha-skill".to_owned()]).unwrap();
    let digest = build_corpus_digest(&tmp.path().join("corpus"), &episodes, sim).unwrap();

    assert_eq!(digest.zero_hit_searches.len(), 1);
    assert_eq!(digest.runtime_telemetry.total_llm_calls, 2);
    assert_eq!(digest.runtime_telemetry.synthesizer_calls, 1);
    assert_eq!(digest.runtime_telemetry.worker_cold_rc_max, 6400);
    assert_eq!(digest.runtime_telemetry.spin_scores_over_half, 1);
    assert_eq!(digest.runtime_telemetry.unregistered_tool_calls, 1);
    assert_eq!(digest.reusable_assets.len(), 2);

    let kb_md = render_kb_gaps_md(&digest);
    let assets_md = render_reusable_assets_md(&digest);
    let tuning_md = render_tuning_recommendations_md(&digest);
    assert!(kb_md.contains("rare_token"));
    assert!(assets_md.contains("offline_playbook.md"));
    assert!(assets_md.contains("replay_solve.py"));
    assert!(tuning_md.contains("Synthesizer avg latency"));
    assert!(tuning_md.contains("Malformed tool-name"));
}

#[test]
fn proposal_gate_rejects_anti_overfit_and_fp_regressions() {
    assert!(lint_anti_overfit("Use rg with broader synonyms when zero hits occur.").is_ok());
    assert!(lint_anti_overfit("Connect to 10.20.30.40:8000 first.").is_err());
    assert!(lint_anti_overfit("Session 12345678-1234-1234-1234-123456789abc failed.").is_err());
    assert!(lint_anti_overfit("Read /.qioqio/sessions/abc/events.jsonl directly.").is_err());

    let tmp = TestTempDir::new("gate");
    let builtin = tmp.path().join("builtin");
    create_sample_builtin_skill(&builtin);
    let ep_hit = tmp.path().join("corpus/ep_search/events.jsonl");
    let ep_clean = tmp.path().join("corpus/ep_clean/events.jsonl");
    write_events_jsonl(&ep_hit, search_zero_hit_events_exit_0());
    write_events_jsonl(&ep_clean, unrelated_python_events());

    let episodes = vec![
        CorpusEpisodeSpec {
            id: "ep_search".to_owned(),
            events_path: ep_hit,
            tags: vec![],
            is_resumed: false,
            expected_imprints: vec!["search-zero-hit".to_owned()],
            forbidden_imprints: vec![],
        },
        CorpusEpisodeSpec {
            id: "ep_clean".to_owned(),
            events_path: ep_clean,
            tags: vec![],
            is_resumed: false,
            expected_imprints: vec![],
            forbidden_imprints: vec!["search-zero-hit".to_owned()],
        },
    ];
    let base = simulate_corpus(
        &episodes,
        std::slice::from_ref(&builtin),
        &[],
        &["alpha-skill".to_owned()],
    )
    .unwrap();

    let bundle = ReflectionProposalBundle {
        summary: "Test mixed proposals".to_owned(),
        trigger_patches: vec![
            ImprintOverlayProposal {
                proposal_id: "tp_good".to_owned(),
                target_skill: "alpha-skill".to_owned(),
                rationale: "Match zero-output exit_code 0".to_owned(),
                imprint: SkillImprintSpec {
                    id: "search-zero-hit".to_owned(),
                    priority: ImprintPriority::High,
                    decay_turns: 1,
                    cooldown_turns: 6,
                    max_fires_per_session: Some(2),
                    suppression_scope: qioqio_plugins::m02_progressive_skills::SuppressionScope::Session,
                    suppress_window_turns: None,
                    suppress_during_wrapup: None,
                    suppress_on_ledger_delta: false,
                    cancel_on_tools: Vec::new(),
                    cancel_on_args_regex: None,
                    require_tools_unlocked: Vec::new(),
                    require_context_regex: None,
                    suppress_on_history_regex: None,
                    trigger: ImprintTriggerSpec::ToolCallOutcome {
                        tool_names: vec!["bash_pty".to_owned()],
                        args_regex: Some(r"(?i)\brg\b".to_owned()),
                        exit_codes: vec![0, 1],
                        empty_output: Some(true),
                    },
                    body: "Broaden synonyms when local search returns empty output.".to_owned(),
                },
            },
            ImprintOverlayProposal {
                proposal_id: "tp_overfit".to_owned(),
                target_skill: "alpha-skill".to_owned(),
                rationale: "Hardcoded IP should fail".to_owned(),
                imprint: SkillImprintSpec {
                    id: "bad-ip-rule".to_owned(),
                    priority: ImprintPriority::Normal,
                    decay_turns: 1,
                    cooldown_turns: 4,
                    max_fires_per_session: Some(1),
                    suppression_scope: qioqio_plugins::m02_progressive_skills::SuppressionScope::Session,
                    suppress_window_turns: None,
                    suppress_during_wrapup: None,
                    suppress_on_ledger_delta: false,
                    cancel_on_tools: Vec::new(),
                    cancel_on_args_regex: None,
                    require_tools_unlocked: Vec::new(),
                    require_context_regex: None,
                    suppress_on_history_regex: None,
                    trigger: ImprintTriggerSpec::ToolCallOutcome {
                        tool_names: vec!["bash_pty".to_owned()],
                        args_regex: Some(r"curl".to_owned()),
                        exit_codes: vec![0],
                        empty_output: Some(false),
                    },
                    body: "Always check 192.168.1.50 first.".to_owned(),
                },
            },
        ],
        ..ReflectionProposalBundle::default()
    };

    let outcome = validate_proposal_bundle(
        &bundle,
        &episodes,
        &[builtin],
        &[],
        &["alpha-skill".to_owned()],
        &base,
    )
    .unwrap();
    assert_eq!(outcome.accepted.trigger_patches.len(), 1);
    assert_eq!(outcome.accepted.trigger_patches[0].proposal_id, "tp_good");
    assert_eq!(outcome.rejected.len(), 1);
    assert_eq!(outcome.rejected[0].proposal_id, "tp_overfit");
    assert_eq!(
        outcome.sim_comparison.as_ref().unwrap().verdict,
        SimGateVerdict::Pass
    );
}

struct SequenceMockLlm {
    responses: Mutex<Vec<String>>,
    seen_prompts: Mutex<Vec<String>>,
}

impl SequenceMockLlm {
    fn new(responses: Vec<String>) -> Self {
        Self {
            responses: Mutex::new(responses),
            seen_prompts: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl LlmProvider for SequenceMockLlm {
    fn provider_id(&self) -> &str {
        "sequence-mock"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let prompt = request
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        self.seen_prompts.lock().unwrap().push(prompt);
        let mut q = self.responses.lock().unwrap();
        let next = if q.is_empty() {
            "{}".to_owned()
        } else {
            q.remove(0)
        };
        Ok(LlmResponse {
            model: request.model,
            content: next,
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

#[tokio::test]
async fn async_reflector_self_corrects_and_apply_writes_isolated_overlay_loaded_by_m02() {
    let tmp = TestTempDir::new("e2e");
    let builtin = tmp.path().join("builtin");
    create_sample_builtin_skill(&builtin);
    let builtin_before =
        std::fs::read_to_string(builtin.join("alpha-skill/imprints/search-zero-hit.yaml")).unwrap();

    let ep_hit = tmp.path().join("corpus/ep_search/events.jsonl");
    write_events_jsonl(&ep_hit, search_zero_hit_events_exit_0());
    let episodes = vec![CorpusEpisodeSpec {
        id: "ep_search".to_owned(),
        events_path: ep_hit,
        tags: vec![],
        is_resumed: false,
        expected_imprints: vec!["search-zero-hit".to_owned()],
        forbidden_imprints: vec![],
    }];

    // Draft 1 violates anti-overfit (private IP); Draft 2 corrects it + adds a clean reference note!
    let draft1 = json!({
        "summary": "Initial draft with IP violation",
        "trigger_patches": [{
            "proposal_id": "tp_search_fix",
            "target_skill": "alpha-skill",
            "rationale": "Fix zero-hit trigger",
            "imprint": {
                "id": "search-zero-hit",
                "priority": "high",
                "decay_turns": 1,
                "cooldown_turns": 6,
                "max_fires_per_session": 2,
                "suppress_on_ledger_delta": false,
                "trigger": {"kind": "tool_call_outcome", "tool_names": ["bash_pty"], "args_regex": "(?i)\\brg\\b", "exit_codes": [0, 1], "empty_output": true},
                "body": "Query 10.0.1.99 when search returns empty."
            }
        }]
    })
    .to_string();

    let draft2 = json!({
        "summary": "Corrected generalizable overlay",
        "trigger_patches": [{
            "proposal_id": "tp_search_fix",
            "target_skill": "alpha-skill",
            "rationale": "Match both exit_code 0 and 1 on empty search output",
            "imprint": {
                "id": "search-zero-hit",
                "priority": "high",
                "decay_turns": 1,
                "cooldown_turns": 6,
                "max_fires_per_session": 2,
                "suppress_on_ledger_delta": false,
                "trigger": {"kind": "tool_call_outcome", "tool_names": ["bash_pty"], "args_regex": "(?i)\\brg\\b", "exit_codes": [0, 1], "empty_output": true},
                "body": "OVERLAY_VERIFIED_BODY: Broaden search terms when local grep returns empty output."
            }
        }],
        "resource_gaps": [{
            "proposal_id": "rg_synonym_table",
            "target_skill": "alpha-skill",
            "reference_slug": "search-synonyms",
            "rationale": "Capture recurring search synonyms",
            "markdown": "# Search Synonyms\nTry alternate module names when exact lookup fails.\n"
        }]
    })
    .to_string();

    let mock_llm = Arc::new(SequenceMockLlm::new(vec![draft1, draft2]));
    let out_dir = tmp.path().join("reports");
    let cfg = ReflectRunConfig {
        corpus_path: tmp.path().join("corpus"),
        skill_roots: vec![builtin.clone()],
        overlay_roots: vec![],
        skill_filter: vec!["alpha-skill".to_owned()],
        out_dir,
        model: "mock-reflector".to_owned(),
        max_self_correction_retries: 1,
        focus_instructions: Vec::new(),
        allowed_kinds: BTreeSet::new(),
        sanitize_gate_enabled: true,
    };

    let artifact = run_async_reflection(&cfg, &episodes, Some(mock_llm.clone()))
        .await
        .unwrap();
    assert_eq!(mock_llm.seen_prompts.lock().unwrap().len(), 2);
    assert!(mock_llm.seen_prompts.lock().unwrap()[1].contains("anti-overfit violation"));
    assert_eq!(artifact.accepted_count, 2);
    assert_eq!(artifact.rejected_count, 0);
    assert!(artifact.report_md_path.is_file());
    assert!(artifact.kb_gaps_path.is_file());
    assert!(artifact.reusable_assets_path.is_file());
    assert!(artifact.tuning_recommendations_path.is_file());
    assert!(artifact.report_dir.join("patches/tp_search_fix.diff").is_file());

    // 1) Physical builtin lock: applying into builtin dir MUST fail closed!
    assert!(
        apply_reflection_proposals(
            &artifact.proposals_json_path,
            &builtin,
            std::slice::from_ref(&builtin),
            &[],
        )
        .is_err(),
        "apply must physically refuse writing into builtin skills dir"
    );

    // 2) Apply strictly to isolated overlay dir.
    let isolated_overlay = tmp.path().join("zzz_isolated_overlay");
    let res1 = apply_reflection_proposals(
        &artifact.proposals_json_path,
        &isolated_overlay,
        std::slice::from_ref(&builtin),
        &[],
    )
    .unwrap();
    assert_eq!(res1.written_files.len(), 2);
    assert!(res1.archive_dir.is_none());

    // 3) Re-applying archives the prior overlay files reversibly into `.archive/<stamp>/`.
    let res2 = apply_reflection_proposals(
        &artifact.proposals_json_path,
        &isolated_overlay,
        std::slice::from_ref(&builtin),
        &[],
    )
    .unwrap();
    assert!(res2.archive_dir.as_ref().is_some_and(|p| p.is_dir()));

    // 4) Builtin skill stayed 100% untouched byte-for-byte.
    let builtin_after =
        std::fs::read_to_string(builtin.join("alpha-skill/imprints/search-zero-hit.yaml")).unwrap();
    assert_eq!(builtin_before, builtin_after);

    // 5) Prove live M02 immediately loads the applied isolated overlay imprint AND reference doc!
    let compiled = load_compiled_imprints_with_overlays(
        std::slice::from_ref(&builtin),
        std::slice::from_ref(&isolated_overlay),
        &["alpha-skill".to_owned()],
    );
    assert_eq!(compiled.len(), 1);
    assert!(compiled[0].spec.body.contains("OVERLAY_VERIFIED_BODY"));

    let work_dir = tmp.path().join("untrusted_workspace");
    std::fs::create_dir_all(&work_dir).unwrap();
    let plugin = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![builtin.clone()],
        overlay_roots: vec![isolated_overlay.clone()],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default()
            .with_force_enable(vec!["alpha-skill".to_owned()])
            .with_quarantine_workspace_skills(true),
    );
    plugin.set_builtin_skill_roots(vec![builtin]);
    let bundle = plugin.render_forced_skills_static_bundle(&work_dir, &work_dir);
    assert!(bundle.loaded_skills.contains(&"alpha-skill".to_owned()));
    assert!(bundle.prefix_block.contains("Base guidance."));
    assert!(
        bundle
            .imprints
            .iter()
            .any(|r| r.spec.id == "search-zero-hit" && r.spec.body.contains("OVERLAY_VERIFIED_BODY"))
    );
    assert!(
        isolated_overlay
            .join("alpha-skill/references/search-synonyms.md")
            .is_file()
    );
}

#[test]
fn resource_gap_proposal_checks_slug_and_size() {
    let tmp = TestTempDir::new("resgap");
    let builtin = tmp.path().join("builtin");
    create_sample_builtin_skill(&builtin);
    let base = simulate_corpus(&[], std::slice::from_ref(&builtin), &[], &[]).unwrap();
    let bundle = ReflectionProposalBundle {
        resource_gaps: vec![ResourceGapProposal {
            proposal_id: "rg_bad_slug".to_owned(),
            target_skill: "../escape".to_owned(),
            reference_slug: "ok".to_owned(),
            rationale: "bad traversal".to_owned(),
            markdown: "# ok".to_owned(),
        }],
        ..ReflectionProposalBundle::default()
    };
    let outcome = validate_proposal_bundle(&bundle, &[], &[builtin], &[], &[], &base).unwrap();
    assert!(outcome.accepted.resource_gaps.is_empty());
    assert_eq!(outcome.rejected.len(), 1);
}

#[test]
fn parse_proposal_kinds_handles_aliases_and_rejects_unknown() {
    let parsed = parse_proposal_kinds(&[
        "reusable_notes,resource-gaps".to_owned(),
        "tuning".to_owned(),
    ])
    .unwrap();
    assert_eq!(parsed.len(), 3);
    assert!(parsed.contains(&ProposalKind::ReusableNotes));
    assert!(parsed.contains(&ProposalKind::ResourceGaps));
    assert!(parsed.contains(&ProposalKind::TuningSuggestions));

    let all = parse_proposal_kinds(&["reusable_notes".to_owned(), "all".to_owned()]).unwrap();
    assert!(all.is_empty(), "'all' expands to unrestricted kind allowlist");

    assert!(parse_proposal_kinds(&["nonexistent_kind".to_owned()]).is_err());
}

#[test]
fn sanitize_gate_toggle_allows_correlated_details_when_disabled_and_never_truncates_notes() {
    let tmp = TestTempDir::new("gate_toggle");
    let builtin = tmp.path().join("builtin");
    create_sample_builtin_skill(&builtin);
    let base = simulate_corpus(&[], std::slice::from_ref(&builtin), &[], &[]).unwrap();

    // Long untruncated note (>12KB) containing a private IPv4 and session path for correlated tasks.
    let long_body = format!(
        "# Shared Environment Notes\n- Shared service host: 10.20.30.40:8080\n- Cached workspace path: /tmp/qioqio-shared/tool.bin\n{}\nTAIL_MARKER_PRESERVED_VERBATIM",
        "- verified tool behavior line\n".repeat(450)
    );
    assert!(long_body.len() > 12_000);

    let bundle = ReflectionProposalBundle {
        reusable_notes: vec![ReusableNoteProposal {
            proposal_id: "rn_shared_env".to_owned(),
            scope: "global_env".to_owned(),
            title: "Shared Environment & Tooling".to_owned(),
            rationale: "Reuse verified tool paths and correlated host details".to_owned(),
            markdown: long_body.clone(),
        }],
        tuning_suggestions: vec!["should be filtered out when kinds=reusable_notes".to_owned()],
        ..ReflectionProposalBundle::default()
    };

    // 1) Gate enabled (default): private IPv4 is rejected.
    let gated = validate_proposal_bundle_with_options(
        &bundle,
        &[],
        std::slice::from_ref(&builtin),
        &[],
        &[],
        &base,
        &ValidationOptions {
            sanitize_gate_enabled: true,
            allowed_kinds: BTreeSet::from([ProposalKind::ReusableNotes]),
        },
    )
    .unwrap();
    assert!(gated.accepted.reusable_notes.is_empty());
    assert_eq!(gated.rejected.len(), 1);
    assert!(gated.rejected[0].reason.contains("anti-overfit violation"));
    assert!(gated.accepted.tuning_suggestions.is_empty());

    // 2) Gate disabled: correlated details AND full untruncated >12KB markdown pass verbatim.
    let ungated = validate_proposal_bundle_with_options(
        &bundle,
        &[],
        std::slice::from_ref(&builtin),
        &[],
        &[],
        &base,
        &ValidationOptions {
            sanitize_gate_enabled: false,
            allowed_kinds: BTreeSet::from([ProposalKind::ReusableNotes]),
        },
    )
    .unwrap();
    assert_eq!(ungated.rejected.len(), 0);
    assert_eq!(ungated.accepted.reusable_notes.len(), 1);
    assert_eq!(ungated.accepted.reusable_notes[0].markdown, long_body);
    assert!(
        ungated.accepted.reusable_notes[0]
            .markdown
            .contains("10.20.30.40:8080")
    );
    assert!(
        ungated.accepted.reusable_notes[0]
            .markdown
            .ends_with("TAIL_MARKER_PRESERVED_VERBATIM")
    );
    assert!(ungated.accepted.tuning_suggestions.is_empty());
}

#[tokio::test]
async fn reflect_run_passes_custom_focus_and_emits_untruncated_reusable_notes_md() {
    let tmp = TestTempDir::new("custom_focus");
    let builtin = tmp.path().join("builtin");
    create_sample_builtin_skill(&builtin);

    let ep = tmp.path().join("corpus/ep1/events.jsonl");
    write_events_jsonl(&ep, search_zero_hit_events_exit_0());
    let episodes = vec![CorpusEpisodeSpec {
        id: "ep1".to_owned(),
        events_path: ep,
        tags: vec![],
        is_resumed: false,
        expected_imprints: vec![],
        forbidden_imprints: vec![],
    }];

    let long_md = format!(
        "- Tool check: /usr/local/bin/sample-cli works with `--static`.\n{}\nEND_SENTINEL",
        "- Detail row\n".repeat(300)
    );
    let resp = json!({
        "summary": "Distilled tool environment notes.",
        "reusable_notes": [{
            "proposal_id": "rn_env_tools",
            "scope": "global_env",
            "title": "Container Tool Inventory & Quirks",
            "rationale": "Avoid redundant environment probing across runs",
            "markdown": long_md,
        }],
        "tuning_suggestions": ["ignored because kinds=reusable_notes"]
    })
    .to_string();

    let mock_llm = Arc::new(SequenceMockLlm::new(vec![resp]));
    let out_dir = tmp.path().join("reports");
    let focus_text = "Document verified container binaries, broken flags, and reusable workflows for subsequent runs.";
    let cfg = ReflectRunConfig {
        corpus_path: tmp.path().join("corpus"),
        skill_roots: vec![builtin],
        overlay_roots: vec![],
        skill_filter: vec!["alpha-skill".to_owned()],
        out_dir,
        model: "mock-reflector".to_owned(),
        max_self_correction_retries: 1,
        focus_instructions: vec![focus_text.to_owned()],
        allowed_kinds: BTreeSet::from([ProposalKind::ReusableNotes]),
        sanitize_gate_enabled: false,
    };

    let artifact = run_async_reflection(&cfg, &episodes, Some(mock_llm.clone()))
        .await
        .unwrap();
    let prompts = mock_llm.seen_prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("## Custom Distillation Focus"));
    assert!(prompts[0].contains(focus_text));
    assert!(prompts[0].contains("Populate ONLY these fields: `reusable_notes`"));

    assert_eq!(artifact.accepted_count, 1);
    assert_eq!(artifact.rejected_count, 0);
    assert!(artifact.reusable_notes_path.is_file());
    let notes_md = std::fs::read_to_string(&artifact.reusable_notes_path).unwrap();
    assert!(notes_md.contains("Container Tool Inventory & Quirks"));
    assert!(notes_md.contains("END_SENTINEL"));
    assert!(artifact.outcome.accepted.tuning_suggestions.is_empty());
}
