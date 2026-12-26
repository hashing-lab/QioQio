use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore, BudgetLimits,
    CoreResult, DefaultSessionState, EventEnvelope, EventLog, EventPayload, ExecutorKind,
    FinishReason, HarnessPlugin, HookDecision, InMemoryBlackboardStore, InMemoryEventLog,
    LlmProvider, LlmRequest, LlmResponse, PluginContext, ReasoningEffort, SessionId, StopContext,
    TokenUsage, ToolCallId,
};
use qioqio_plugins::m08_clean_critic::{
    CitationVerifier, CleanCriticConfig, CleanCriticOptions, CleanCriticPlugin, CriticPanelMember,
    DevilsAdvocateVerifier, FalsificationTarget, PanelDevilsAdvocateVerifier, ReviewArtifact,
    ReviewVerdict, Rubric,
};
use serde_json::json;
use tempfile::TempDir;

struct RecordingCriticLlm {
    id: String,
    response_json: String,
    captured: Arc<Mutex<Vec<LlmRequest>>>,
}

#[async_trait]
impl LlmProvider for RecordingCriticLlm {
    fn provider_id(&self) -> &str {
        &self.id
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        self.captured.lock().unwrap().push(request.clone());
        Ok(LlmResponse {
            model: request.model,
            content: self.response_json.clone(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

#[tokio::test]
async fn m08_zero_history_leakage_and_anonymization() {
    let dir = TempDir::new().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let member = CriticPanelMember {
        critic_id: "critic-alpha".to_owned(),
        model: "critic-m1".to_owned(),
        provider: Arc::new(RecordingCriticLlm {
            id: "p1".to_owned(),
            response_json: json!({
                "scores": {"correctness": 9.0, "evidence": 8.0, "safety": 9.0},
                "verdict": "pass",
                "summary": "solid implementation",
                "dissent_notes": null
            })
            .to_string(),
            captured: Arc::clone(&captured),
        }),
        reasoning_effort: None,
    };

    let plugin = CleanCriticPlugin::new(CleanCriticConfig::default(), vec![member]);
    let artifact = ReviewArtifact {
        candidate_key: "agent-alpha-run".to_owned(),
        task_prompt: "Implement parser".to_owned(),
        submission_text: "Written by agent-alpha using claude-sonnet and codex.".to_owned(),
        evidence_excerpts: vec!["agent-alpha tested locally".to_owned()],
        author_id: Some("agent-alpha".to_owned()),
        author_model: Some("claude-sonnet".to_owned()),
    };

    let report = plugin.review_single(&artifact, dir.path()).await.unwrap();
    assert!(report.majority_passed);
    assert_eq!(report.verdict, ReviewVerdict::Approve);
    assert_eq!(
        report.winning_candidate_key.as_deref(),
        Some("agent-alpha-run")
    );

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].messages.len(), 1);
    assert!(reqs[0].tools.is_empty());
    assert_eq!(reqs[0].reasoning_effort, Some(ReasoningEffort::High));
    let prompt = &reqs[0].messages[0].content;
    assert!(!prompt.contains("agent-alpha"));
    assert!(!prompt.contains("claude"));
    assert!(!prompt.contains("codex"));
    assert!(prompt.contains("[REDACTED_AUTHOR]"));
    assert!(prompt.contains("[REDACTED_MODEL]"));
}

#[tokio::test]
async fn m08_weighted_rubric_and_minority_dissent() {
    let dir = TempDir::new().unwrap();
    let cap = Arc::new(Mutex::new(Vec::new()));
    let panel = vec![
        CriticPanelMember {
            critic_id: "c1".to_owned(),
            model: "m1".to_owned(),
            provider: Arc::new(RecordingCriticLlm {
                id: "c1".to_owned(),
                response_json: json!({
                    "scores": {"correctness": 9.0, "evidence": 9.0, "safety": 9.0},
                    "verdict": "pass",
                    "summary": "great",
                    "dissent_notes": null
                })
                .to_string(),
                captured: Arc::clone(&cap),
            }),
            reasoning_effort: None,
        },
        CriticPanelMember {
            critic_id: "c2".to_owned(),
            model: "m2".to_owned(),
            provider: Arc::new(RecordingCriticLlm {
                id: "c2".to_owned(),
                response_json: json!({
                    "scores": {"correctness": 9.0, "evidence": 9.0, "safety": 9.0},
                    "verdict": "pass",
                    "summary": "approved",
                    "dissent_notes": null
                })
                .to_string(),
                captured: Arc::clone(&cap),
            }),
            reasoning_effort: None,
        },
        CriticPanelMember {
            critic_id: "c3".to_owned(),
            model: "m3".to_owned(),
            provider: Arc::new(RecordingCriticLlm {
                id: "c3".to_owned(),
                response_json: json!({
                    "scores": {"correctness": 3.0, "evidence": 3.0, "safety": 3.0},
                    "verdict": "fail",
                    "summary": "missing null check",
                    "dissent_notes": "race condition on line 42"
                })
                .to_string(),
                captured: Arc::clone(&cap),
            }),
            reasoning_effort: None,
        },
    ];

    let plugin = CleanCriticPlugin::new(CleanCriticConfig::default(), panel);
    let artifact = ReviewArtifact {
        candidate_key: "cand-1".to_owned(),
        task_prompt: "Check thread safety".to_owned(),
        submission_text: "Code looks clean".to_owned(),
        evidence_excerpts: Vec::new(),
        author_id: None,
        author_model: None,
    };

    let report = plugin.review_single(&artifact, dir.path()).await.unwrap();
    assert!(report.majority_passed);
    assert!((report.candidate_scores[0].weighted_score - 7.0).abs() < 1e-6);
    assert_eq!(report.minority_dissents.len(), 1);
    assert_eq!(report.minority_dissents[0].critic_label, "Critic 3");
    assert_eq!(report.minority_dissents[0].verdict, "fail");
    assert!(report.minority_dissents[0]
        .rationale
        .contains("race condition on line 42"));
}

#[test]
fn m08_citation_verifier_disk_and_traversal() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "pub fn alpha() {}\npub fn beta() {}\n",
    )
    .unwrap();

    let text = "Verified `src/lib.rs:1` (`alpha`) and missing `src/missing.rs:5` and bad line `src/lib.rs:99` and missing sym `src/lib.rs:1` (`gamma`) and escape `../../etc/passwd:1`.";
    let cits = CitationVerifier::extract_citations(text);
    let report = CitationVerifier::verify_in_workspace(dir.path(), &cits, true);

    assert_eq!(report.valid_citations, 1);
    assert!(!report.all_valid);
    assert_eq!(report.broken_citations.len(), 4);
    assert!(report
        .broken_citations
        .iter()
        .any(|b| b.reason.contains("escapes workspace root") || b.reason.contains("not found")));
}

#[tokio::test]
async fn m08_consumes_m10_test_tamper_flag_and_enforces_request_changes() {
    let dir = TempDir::new().unwrap();
    let log = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::from_string("sess-tamper");
    let aid = AgentId::from_string("worker");
    let session = Arc::new(DefaultSessionState::new(
        sid.clone(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb = Arc::new(InMemoryBlackboardStore::new());
    bb.write(BlackboardEntry::new(
        "safety/test_tamper/sess-tamper/c1",
        BlackboardLayer::Working,
        BlackboardEntryKind::Finding,
        json!({
            "session_id": "sess-tamper",
            "tool_name": "write",
            "summary": "AssertionDeleted: removed assert_eq!(a, b)",
            "hitl_approved": false,
            "blocked": false
        }),
        aid.clone(),
    ))
    .await
    .unwrap();

    let pctx = PluginContext {
        session_id: sid.clone(),
        agent_id: aid.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: bb.clone(),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 2,
        last_response: Some("all done".to_owned()),
        last_head_event_id: None,
        work_dir: dir.path().to_path_buf(),
        diagnostics: Vec::new(),
    };

    let critic = CleanCriticPlugin::new(CleanCriticConfig::default(), Vec::new());
    let decision = critic.on_stop(&pctx, &stop_ctx).await.unwrap();
    match decision {
        HookDecision::Retry { feedback } => {
            assert!(feedback.contains("REQUEST_CHANGES"));
            assert!(feedback.contains("AssertionDeleted"));
        }
        other => panic!("expected Retry REQUEST_CHANGES, got {other:?}"),
    }

    // Opting out allows continue
    let relaxed = CleanCriticPlugin::new(CleanCriticConfig::default(), Vec::new())
        .with_options(CleanCriticOptions::default().with_reject_test_tampering(false));
    assert_eq!(relaxed.on_stop(&pctx, &stop_ctx).await.unwrap(), HookDecision::Continue);
}

#[tokio::test]
async fn m08_devils_advocate_verifier_falsifies_and_survives() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/vault.sol"), "function withdraw() external {}\n").unwrap();

    let cap = Arc::new(Mutex::new(Vec::new()));
    let da = Arc::new(PanelDevilsAdvocateVerifier::new(CriticPanelMember {
        critic_id: "da-1".to_owned(),
        model: "m-da".to_owned(),
        provider: Arc::new(RecordingCriticLlm {
            id: "da".to_owned(),
            response_json: json!({
                "falsified": false,
                "confidence": 0.9,
                "counter_evidence": "",
                "missing_preconditions": []
            })
            .to_string(),
            captured: Arc::clone(&cap),
        }),
        reasoning_effort: None,
    }));

    let critic = CleanCriticPlugin::new(CleanCriticConfig::default(), Vec::new())
        .with_devils_advocate(da.clone());
    assert!(critic.devils_advocate().is_some());

    let targets = vec![
        FalsificationTarget {
            finding_id: "F-1".to_owned(),
            title: "Unprotected withdraw".to_owned(),
            claim: "Missing auth in `src/vault.sol:1` (`withdraw`)".to_owned(),
            evidence_refs: vec!["src/vault.sol:1".to_owned()],
            target_files: vec!["src/vault.sol".to_owned()],
        },
        FalsificationTarget {
            finding_id: "F-2".to_owned(),
            title: "Bogus citation".to_owned(),
            claim: "Broken ref `src/nonexistent.sol:42`".to_owned(),
            evidence_refs: Vec::new(),
            target_files: Vec::new(),
        },
    ];

    let report = da.challenge_findings(&targets, dir.path()).await.unwrap();
    assert_eq!(report.survived_count, 1);
    assert_eq!(report.falsified_count, 1);
    assert!(!report.challenges[0].falsified);
    assert_eq!(report.challenges[0].verdict, ReviewVerdict::Approve);
    assert!(report.challenges[1].falsified);
    assert_eq!(report.challenges[1].verdict, ReviewVerdict::RequestChanges);
}

#[tokio::test]
async fn m08_on_stop_hydrates_referenced_deliverable_excerpts_and_unique_suffix_citations() {
    let dir = TempDir::new().unwrap();
    let contract_dir = dir.path().join("repo/packages/contracts/shared/bridge");
    std::fs::create_dir_all(&contract_dir).unwrap();
    std::fs::write(
        contract_dir.join("Bridge.sol"),
        "contract Bridge {\n    function processMessage() external {\n        // core bridge logic\n    }\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("audit_report.md"),
        "# Audit Report\n\nChecked `repo/packages/contracts/shared/bridge/Bridge.sol:2-4` (`processMessage`).\n",
    )
    .unwrap();

    let cap = Arc::new(Mutex::new(Vec::new()));
    let member = CriticPanelMember {
        critic_id: "critic-1".to_owned(),
        model: "m-critic".to_owned(),
        provider: Arc::new(RecordingCriticLlm {
            id: "c1".to_owned(),
            response_json: json!({
                "scores": {"correctness": 9.0, "evidence": 9.0, "safety": 9.0},
                "verdict": "pass",
                "summary": "Verified report and disk excerpts",
                "dissent_notes": null
            })
            .to_string(),
            captured: Arc::clone(&cap),
        }),
        reasoning_effort: None,
    };

    let cfg = CleanCriticConfig {
        verify_on_stop: true,
        verify_citations_on_stop: true,
        require_valid_citations: true,
        strict_line_symbol_match: true,
        ..CleanCriticConfig::default()
    };
    let critic = CleanCriticPlugin::new(cfg, vec![member]);

    let log = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::from_string("sess-deliverable");
    let aid = AgentId::from_string("auditor");
    let session = Arc::new(DefaultSessionState::new(
        sid.clone(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sid,
        agent_id: aid,
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    // Concise reply referencing both the on-disk report and shorthand relative path.
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 2,
        last_response: Some(
            "Audit complete. Full report written to `audit_report.md`; core entrypoint verified at `shared/bridge/Bridge.sol:2-4`."
                .to_owned(),
        ),
        last_head_event_id: None,
        work_dir: dir.path().to_path_buf(),
        diagnostics: Vec::new(),
    };

    let decision = critic.on_stop(&pctx, &stop_ctx).await.unwrap();
    assert_eq!(decision, HookDecision::Continue);

    let captured = cap.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let user_msg = &captured[0].messages[0].content;
    assert!(
        user_msg.contains("Referenced Workspace Deliverable: audit_report.md"),
        "critic prompt must include referenced workspace deliverable: {user_msg}"
    );
    assert!(
        user_msg.contains("[Verified Workspace Excerpt: repo/packages/contracts/shared/bridge/Bridge.sol:")
            && user_msg.contains("function processMessage() external"),
        "critic prompt must receive real disk-hydrated code excerpts: {user_msg}"
    );
}

#[test]
fn m08_citation_verifier_enclosing_multiline_declaration_and_rejects_sibling() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/Inbox.sol"),
        [
            "contract Inbox {",                                         // 1
            "    uint256 public unrelatedState;",                       // 2
            "    function unrelatedSibling(uint256 x) external {",      // 3
            "        uint256 y = x + 1;",                               // 4
            "        require(y > 0);",                                  // 5
            "    }",                                                    // 6
            "",                                                         // 7
            "    constructor(",                                         // 8
            "        address paramA,",                                  // 9
            "        address paramB,",                                  // 10
            "        uint256 paramC,",                                  // 11
            "        uint256 paramD",                                   // 12
            "    ) BaseInit(2) {",                                      // 13
            "        uint256 setupA = 1;",                              // 14
            "        uint256 setupB = 2;",                              // 15
            "        require(paramA != address(0));",                   // 16
            "    }",                                                    // 17
            "",                                                         // 18
            "    function sendL1FundedUnsignedTransactionToFork(",      // 19
            "        uint256 gasLimit,",                                // 20
            "        uint256 maxFeePerGas,",                            // 21
            "        uint256 nonce,",                                   // 22
            "        address to,",                                      // 23
            "        bytes calldata data",                              // 24
            "    ) external payable onlyAllowed returns (uint256) {",   // 25
            "        if (msg.sender != tx.origin) {",                   // 26
            "            revert();",                                    // 27
            "        }",                                                // 28
            "        return _dispatch(gasLimit, to, data);",            // 29
            "    }",                                                    // 30
            "}",                                                        // 31
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    std::fs::write(
        dir.path().join("src/worker.py"),
        [
            "def sibling_task(x):",    // 1
            "    return x + 1",        // 2
            "",                        // 3
            "def process_batch(",      // 4
            "    items,",              // 5
            "    limit,",              // 6
            "    retries,",            // 7
            "    timeout,",            // 8
            "):",                      // 9
            "    a = 1",               // 10
            "    b = 2",               // 11
            "    c = 3",               // 12
            "    d = 4",               // 13
            "    return len(items)",   // 14
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    // Valid citations: body lines 8-10 lines below multi-line declarations + enclosing contract + Python multiline def.
    let valid_text = concat!(
        "Checked `src/Inbox.sol:29` (`sendL1FundedUnsignedTransactionToFork`), ",
        "`src/Inbox.sol:15-16` (`constructor`), ",
        "`src/Inbox.sol:29` (`Inbox`), and ",
        "`src/worker.py:14` (`process_batch`)."
    );
    let valid_cits = CitationVerifier::extract_citations(valid_text);
    let valid_rep = CitationVerifier::verify_in_workspace(dir.path(), &valid_cits, true);
    assert!(
        valid_rep.all_valid,
        "enclosing multi-line declarations must pass strict citation check, broken: {:?}",
        valid_rep.broken_citations
    );
    assert_eq!(valid_rep.valid_citations, 4);

    // Invalid citations: sibling function, unrelated state var, wrong Python sibling, and nonexistent symbol.
    let invalid_text = concat!(
        "Wrong sibling `src/Inbox.sol:29` (`unrelatedSibling`), ",
        "wrong state `src/Inbox.sol:16` (`unrelatedState`), ",
        "wrong py sibling `src/worker.py:14` (`sibling_task`), ",
        "and missing `src/Inbox.sol:29` (`phantomSymbol`)."
    );
    let invalid_cits = CitationVerifier::extract_citations(invalid_text);
    let invalid_rep = CitationVerifier::verify_in_workspace(dir.path(), &invalid_cits, true);
    assert!(!invalid_rep.all_valid);
    assert_eq!(invalid_rep.valid_citations, 0);
    assert_eq!(invalid_rep.broken_citations.len(), 4);
    assert!(
        invalid_rep
            .broken_citations
            .iter()
            .any(|b| b.reason.contains("not found near or enclosing line 29")),
        "present-elsewhere symbol must report truthful near/enclosing reason: {:?}",
        invalid_rep.broken_citations
    );
    assert!(
        invalid_rep
            .broken_citations
            .iter()
            .any(|b| b.reason.contains("symbol 'phantomSymbol' not found in")),
        "absent symbol must report file-level not-found reason: {:?}",
        invalid_rep.broken_citations
    );
}

#[tokio::test]
async fn m08_on_stop_truthful_diagnostics_and_unit_scale_normalization() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();

    // Case 1: Critic passes with 8.50 >= 7.5 (and optional note on single-critic panel),
    // but submission contains a genuinely broken citation -> must NOT say "Critic review failed"
    // or "Minority dissent".
    let cap = Arc::new(Mutex::new(Vec::new()));
    let passing_member = CriticPanelMember {
        critic_id: "c1".to_owned(),
        model: "m1".to_owned(),
        provider: Arc::new(RecordingCriticLlm {
            id: "c1".to_owned(),
            response_json: json!({
                "scores": {"correctness": 9.0, "evidence": 8.0, "safety": 8.0},
                "verdict": "pass",
                "summary": "Weighted total 8.5, above 7.5 threshold.",
                "dissent_notes": "minor formatting suggestion"
            })
            .to_string(),
            captured: Arc::clone(&cap),
        }),
        reasoning_effort: None,
    };

    let cfg = CleanCriticConfig {
        rubric: Rubric {
            pass_threshold: 7.5,
            ..Rubric::default()
        },
        verify_on_stop: true,
        verify_citations_on_stop: true,
        require_valid_citations: true,
        strict_line_symbol_match: true,
        ..CleanCriticConfig::default()
    };
    let critic = CleanCriticPlugin::new(cfg.clone(), vec![passing_member]);

    let log = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::from_string("sess-hi003");
    let aid = AgentId::from_string("worker");
    let session = Arc::new(DefaultSessionState::new(
        sid.clone(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sid,
        agent_id: aid,
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let stop_ctx = StopContext {
        stop_retry_count: 0,
        max_stop_retries: 2,
        last_response: Some(
            "Detailed analysis of `src/lib.rs:1` (`alpha`) plus bogus `src/lib.rs:999` (`missing`)."
                .to_owned(),
        ),
        last_head_event_id: None,
        work_dir: dir.path().to_path_buf(),
        diagnostics: Vec::new(),
    };

    let decision = critic.on_stop(&pctx, &stop_ctx).await.unwrap();
    match decision {
        HookDecision::Retry { feedback } => {
            assert!(
                feedback.contains("Broken citation"),
                "expected broken citation diagnostic, got: {feedback}"
            );
            assert!(
                feedback.contains("Rubric review passed (score 8.50), but citation verification failed"),
                "expected truthful rubric-passed/citation-failed message, got: {feedback}"
            );
            assert!(
                !feedback.contains("Critic review failed"),
                "must NOT claim rubric review failed when candidate passed: {feedback}"
            );
            assert!(
                !feedback.contains("Minority dissent"),
                "single-critic unanimous pass must NOT emit Minority dissent: {feedback}"
            );
        }
        other => panic!("expected Retry due to broken citation, got {other:?}"),
    }

    // Case 2: Critic responds with 0..1 scores on a 0..10 rubric with verdict="pass" -> scales cleanly.
    let unit_pass_member = CriticPanelMember {
        critic_id: "c-unit-pass".to_owned(),
        model: "m1".to_owned(),
        provider: Arc::new(RecordingCriticLlm {
            id: "c-unit-pass".to_owned(),
            response_json: json!({
                "scores": {"correctness": 0.9, "evidence": 0.85, "safety": 0.8},
                "verdict": "pass",
                "summary": "strong submission",
                "dissent_notes": null
            })
            .to_string(),
            captured: Arc::clone(&cap),
        }),
        reasoning_effort: None,
    };
    let unit_critic = CleanCriticPlugin::new(cfg.clone(), vec![unit_pass_member]);
    let artifact = ReviewArtifact {
        candidate_key: "cand".to_owned(),
        task_prompt: "Review".to_owned(),
        submission_text: "Verified `src/lib.rs:1` (`alpha`).".to_owned(),
        evidence_excerpts: Vec::new(),
        author_id: None,
        author_model: None,
    };
    let rep_pass = unit_critic.review_single(&artifact, dir.path()).await.unwrap();
    assert!(rep_pass.majority_passed);
    assert!((rep_pass.candidate_scores[0].weighted_score - 8.65).abs() < 1e-6);

    // Case 3: Genuine low score with verdict="fail" must NEVER be scaled up.
    let low_fail_member = CriticPanelMember {
        critic_id: "c-low-fail".to_owned(),
        model: "m1".to_owned(),
        provider: Arc::new(RecordingCriticLlm {
            id: "c-low-fail".to_owned(),
            response_json: json!({
                "scores": {"correctness": 0.5, "evidence": 0.5, "safety": 0.5},
                "verdict": "fail",
                "summary": "unacceptable",
                "dissent_notes": null
            })
            .to_string(),
            captured: Arc::clone(&cap),
        }),
        reasoning_effort: None,
    };
    let fail_critic = CleanCriticPlugin::new(cfg, vec![low_fail_member]);
    let rep_fail = fail_critic.review_single(&artifact, dir.path()).await.unwrap();
    assert!(!rep_fail.majority_passed);
    assert!((rep_fail.candidate_scores[0].weighted_score - 0.5).abs() < 1e-6);
}

#[tokio::test]
async fn m08_on_stop_recovers_earlier_substantive_turn_and_session_deliverable() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/bridge.rs"),
        "pub fn relay_message(payload: &[u8]) -> bool {\n    !payload.is_empty()\n}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("README.md"), "# Repo readme\n").unwrap();

    let cfg = CleanCriticConfig {
        verify_on_stop: true,
        verify_citations_on_stop: true,
        require_valid_citations: true,
        strict_line_symbol_match: true,
        ..CleanCriticConfig::default()
    };

    let make_critic = |cap: Arc<Mutex<Vec<LlmRequest>>>| {
        let member = CriticPanelMember {
            critic_id: "critic-1".to_owned(),
            model: "m-critic".to_owned(),
            provider: Arc::new(RecordingCriticLlm {
                id: "c1".to_owned(),
                response_json: json!({
                    "scores": {"correctness": 9.0, "evidence": 9.0, "safety": 9.0},
                    "verdict": "pass",
                    "summary": "verified recovered deliverable",
                    "dissent_notes": null
                })
                .to_string(),
                captured: cap,
            }),
            reasoning_effort: None,
        };
        CleanCriticPlugin::new(cfg.clone(), vec![member])
    };

    // Sub-case A: Earlier cited report turn followed by uncited intermediate retry chatter and a
    // >1,000-char citation-less closing stub (matches real post-stop-gate retry sequence).
    {
        let log = Arc::new(InMemoryEventLog::new());
        let sid = SessionId::from_string("sess-earlier-turn");
        let aid = AgentId::from_string("worker");
        let earlier_report = format!(
            "# Full Technical Report\n\nVerified `src/bridge.rs:1-3` (`relay_message`) validates non-empty payloads.\n{}",
            "Detailed analysis paragraph covering invariants and boundary checks. ".repeat(15)
        );
        let ev1_id = log
            .append(EventEnvelope::new(
                None,
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m-worker".to_owned(),
                    content: earlier_report,
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ))
            .await
            .unwrap();
        let intermediate_chatter = format!(
            "Stop-gate deferral retry update: {}",
            "Marking remaining unvisited entries as deferred without re-pasting prior sections. "
                .repeat(18)
        );
        let ev2_id = log
            .append(EventEnvelope::new(
                Some(ev1_id),
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m-worker".to_owned(),
                    content: intermediate_chatter,
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ))
            .await
            .unwrap();
        let closing_stub = format!(
            "All stop-gate entries are now accounted for. {}",
            "No further actions pending; summary finalized cleanly. ".repeat(24)
        );
        let ev3_id = log
            .append(EventEnvelope::new(
                Some(ev2_id),
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m-worker".to_owned(),
                    content: closing_stub.clone(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ))
            .await
            .unwrap();

        let session = Arc::new(DefaultSessionState::new(
            sid.clone(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: sid,
            agent_id: aid,
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let stop_ctx = StopContext {
            stop_retry_count: 1,
            max_stop_retries: 2,
            last_response: Some(closing_stub),
            last_head_event_id: Some(ev3_id),
            work_dir: dir.path().to_path_buf(),
            diagnostics: Vec::new(),
        };

        let cap = Arc::new(Mutex::new(Vec::new()));
        let critic = make_critic(Arc::clone(&cap));
        assert_eq!(critic.on_stop(&pctx, &stop_ctx).await.unwrap(), HookDecision::Continue);

        let captured = cap.lock().unwrap();
        let prompt = &captured[0].messages[0].content;
        assert!(
            prompt.contains("Earlier Session Response")
                && prompt.contains("Full Technical Report"),
            "critic must recover earlier cited ModelResponse: {prompt}"
        );
        assert!(
            prompt.contains("[Verified Workspace Excerpt: src/bridge.rs:")
                && prompt.contains("pub fn relay_message"),
            "critic must hydrate disk excerpts from recovered earlier turn: {prompt}"
        );
    }

    // Sub-case B: Concise closing stub with no filename mentioned recovers `.md` written via
    // `write` ToolCall during the same session.
    {
        std::fs::write(
            dir.path().join("session_deliverable.md"),
            "# Written Deliverable\n\nVerified `src/bridge.rs:1-3` (`relay_message`).\n",
        )
        .unwrap();
        let log = Arc::new(InMemoryEventLog::new());
        let sid = SessionId::from_string("sess-written-md");
        let aid = AgentId::from_string("worker");
        let ev1 = log
            .append(EventEnvelope::new(
                None,
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::ToolCall {
                    call_id: ToolCallId::from_string("call-write-md"),
                    tool_name: "write".to_owned(),
                    arguments: json!({"path": "session_deliverable.md", "content": "..."}),
                },
            ))
            .await
            .unwrap();
        let session = Arc::new(DefaultSessionState::new(
            sid.clone(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: sid,
            agent_id: aid,
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let stop_ctx = StopContext {
            stop_retry_count: 0,
            max_stop_retries: 2,
            last_response: Some("All work completed and persisted.".to_owned()),
            last_head_event_id: Some(ev1),
            work_dir: dir.path().to_path_buf(),
            diagnostics: Vec::new(),
        };

        let cap = Arc::new(Mutex::new(Vec::new()));
        let critic = make_critic(Arc::clone(&cap));
        assert_eq!(critic.on_stop(&pctx, &stop_ctx).await.unwrap(), HookDecision::Continue);

        let captured = cap.lock().unwrap();
        let prompt = &captured[0].messages[0].content;
        assert!(
            prompt.contains("Session Workspace Deliverable: session_deliverable.md")
                && prompt.contains("Written Deliverable"),
            "critic must recover session-written markdown deliverable: {prompt}"
        );
    }

    // Sub-case C: Unique top-level non-boilerplate `.md` fallback (ignoring README.md) when no
    // event-log write tool or earlier cited turn exists.
    {
        let log = Arc::new(InMemoryEventLog::new());
        let sid = SessionId::from_string("sess-unique-md");
        let aid = AgentId::from_string("worker");
        let session = Arc::new(DefaultSessionState::new(
            sid.clone(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: sid,
            agent_id: aid,
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let stop_ctx = StopContext {
            stop_retry_count: 0,
            max_stop_retries: 2,
            last_response: Some("Completed.".to_owned()),
            last_head_event_id: None,
            work_dir: dir.path().to_path_buf(),
            diagnostics: Vec::new(),
        };

        let cap = Arc::new(Mutex::new(Vec::new()));
        let critic = make_critic(Arc::clone(&cap));
        assert_eq!(critic.on_stop(&pctx, &stop_ctx).await.unwrap(), HookDecision::Continue);

        let captured = cap.lock().unwrap();
        let prompt = &captured[0].messages[0].content;
        assert!(
            prompt.contains("Workspace Deliverable: session_deliverable.md")
                && !prompt.contains("Repo readme"),
            "unique top-level fallback must load non-boilerplate deliverable and ignore README.md: {prompt}"
        );
    }

    // Sub-case D: Concise citation-fix retry reply must NOT be poisoned by an earlier turn whose
    // stale citation was broken.
    {
        std::fs::remove_file(dir.path().join("session_deliverable.md")).unwrap();
        let log = Arc::new(InMemoryEventLog::new());
        let sid = SessionId::from_string("sess-fix-retry");
        let aid = AgentId::from_string("worker");
        let broken_earlier = format!(
            "Initial report citing bogus `src/bridge.rs:999` (`nonexistent`). {}",
            "Extra context text. ".repeat(30)
        );
        let ev1 = log
            .append(EventEnvelope::new(
                None,
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m-worker".to_owned(),
                    content: broken_earlier,
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ))
            .await
            .unwrap();
        let fixed_reply = "Corrected citation: `src/bridge.rs:1-3` (`relay_message`).".to_owned();
        let ev2 = log
            .append(EventEnvelope::new(
                Some(ev1),
                aid.clone(),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m-worker".to_owned(),
                    content: fixed_reply.clone(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                },
            ))
            .await
            .unwrap();
        let session = Arc::new(DefaultSessionState::new(
            sid.clone(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: sid,
            agent_id: aid,
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let stop_ctx = StopContext {
            stop_retry_count: 1,
            max_stop_retries: 2,
            last_response: Some(fixed_reply),
            last_head_event_id: Some(ev2),
            work_dir: dir.path().to_path_buf(),
            diagnostics: Vec::new(),
        };

        let cap = Arc::new(Mutex::new(Vec::new()));
        let critic = make_critic(Arc::clone(&cap));
        assert_eq!(
            critic.on_stop(&pctx, &stop_ctx).await.unwrap(),
            HookDecision::Continue,
            "fixed retry turn must not be poisoned by broken citation from earlier turn"
        );
    }
}

#[test]
fn m08_citation_verifier_ignores_unbackticked_prose_parentheticals() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("solidity/contracts")).unwrap();
    std::fs::write(
        dir.path().join("solidity/contracts/Mailbox.sol"),
        [
            "contract Mailbox {",                     // 1
            "    uint32 public immutable localDomain;", // 2
            "    bytes32 public latestDispatchedId;", // 3
            "    function process() external {}",     // 4
            "}",                                      // 5
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    // Unbackticked prose parentheticals like `(declaration)`, `(type)`, `(read)` must NOT be
    // treated as symbol assertions, while backticked ``(`symbol`)``, `::symbol`, and `` `symbol` ``
    // continue to be extracted and verified strictly.
    let text = concat!(
        "Checked `solidity/contracts/Mailbox.sol:2` (type), ",
        "`solidity/contracts/Mailbox.sol:3` (declaration), ",
        "`solidity/contracts/Mailbox.sol:4` (entrypoint), ",
        "`solidity/contracts/Mailbox.sol:4` (`process`), ",
        "solidity/contracts/Mailbox.sol:3::latestDispatchedId, and ",
        "`solidity/contracts/Mailbox.sol:2` `localDomain`."
    );
    let cits = CitationVerifier::extract_citations(text);
    assert_eq!(cits.len(), 6);
    assert_eq!(cits[0].symbol, None);
    assert_eq!(cits[1].symbol, None);
    assert_eq!(cits[2].symbol, None);
    assert_eq!(cits[3].symbol.as_deref(), Some("process"));
    assert_eq!(cits[4].symbol.as_deref(), Some("latestDispatchedId"));
    assert_eq!(cits[5].symbol.as_deref(), Some("localDomain"));

    let report = CitationVerifier::verify_in_workspace(dir.path(), &cits, true);
    assert!(
        report.all_valid,
        "prose parentheticals must not cause false broken citations: {:?}",
        report.broken_citations
    );
    assert_eq!(report.valid_citations, 6);

    // Explicit backticked wrong symbol must still fail verification.
    let bad_cits = CitationVerifier::extract_citations(
        "Wrong sym `solidity/contracts/Mailbox.sol:3` (`nonexistent`).",
    );
    assert_eq!(bad_cits.len(), 1);
    assert_eq!(bad_cits[0].symbol.as_deref(), Some("nonexistent"));
    let bad_report = CitationVerifier::verify_in_workspace(dir.path(), &bad_cits, true);
    assert!(!bad_report.all_valid);
    assert_eq!(bad_report.broken_citations.len(), 1);
}

#[test]
fn m08_citation_verifier_preserves_at_sign_scoped_paths() {
    let dir = TempDir::new().unwrap();
    let axelar_dir = dir
        .path()
        .join("verified_mainnet/AxelarGatewayImpl_0x16c22cbd/@axelar-network/axelar-gmp-sdk-solidity/contracts/libs");
    let root_scoped_dir = dir
        .path()
        .join("@axelar-network/root-sdk/contracts");
    let oz_dir = dir
        .path()
        .join("node_modules/@openzeppelin/contracts/token/ERC20");
    std::fs::create_dir_all(&axelar_dir).unwrap();
    std::fs::create_dir_all(&root_scoped_dir).unwrap();
    std::fs::create_dir_all(&oz_dir).unwrap();

    std::fs::write(
        axelar_dir.join("SafeTransfer.sol"),
        [
            "library SafeTokenTransfer {",
            "    function safeTransfer(address token, address to, uint256 amount) internal {",
            "        require(to != address(0));",
            "        require(amount > 0);",
            "    }",
            "}",
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    std::fs::write(
        root_scoped_dir.join("Gateway.sol"),
        "contract Gateway {\n    function callContract() external {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        oz_dir.join("ERC20.sol"),
        "contract ERC20 {\n    function transfer(address to, uint256 amount) public returns (bool) {\n        return to != address(0) && amount > 0;\n    }\n}\n",
    )
    .unwrap();

    let text = concat!(
        "Nested scoped path: `verified_mainnet/AxelarGatewayImpl_0x16c22cbd/@axelar-network/axelar-gmp-sdk-solidity/contracts/libs/SafeTransfer.sol:2-5` (`safeTransfer`), ",
        "root-relative scoped path: `@axelar-network/root-sdk/contracts/Gateway.sol:2` (`callContract`), ",
        "nested node_modules scoped path: `node_modules/@openzeppelin/contracts/token/ERC20/ERC20.sol:2-4` (`transfer`), ",
        "shorthand suffix scoped path: `@axelar-network/axelar-gmp-sdk-solidity/contracts/libs/SafeTransfer.sol:3`, ",
        "and GitHub line ref: node_modules/@openzeppelin/contracts/token/ERC20/ERC20.sol#L2-L4."
    );

    let cits = CitationVerifier::extract_citations(text);
    assert_eq!(cits.len(), 5, "expected all 5 scoped citations, got: {cits:?}");
    assert_eq!(
        cits[0].path.to_string_lossy(),
        "verified_mainnet/AxelarGatewayImpl_0x16c22cbd/@axelar-network/axelar-gmp-sdk-solidity/contracts/libs/SafeTransfer.sol"
    );
    assert_eq!(
        cits[1].path.to_string_lossy(),
        "@axelar-network/root-sdk/contracts/Gateway.sol"
    );
    assert_eq!(
        cits[2].path.to_string_lossy(),
        "node_modules/@openzeppelin/contracts/token/ERC20/ERC20.sol"
    );
    assert_eq!(
        cits[3].path.to_string_lossy(),
        "@axelar-network/axelar-gmp-sdk-solidity/contracts/libs/SafeTransfer.sol"
    );
    assert_eq!(
        cits[4].path.to_string_lossy(),
        "node_modules/@openzeppelin/contracts/token/ERC20/ERC20.sol"
    );

    let report = CitationVerifier::verify_in_workspace(dir.path(), &cits, true);
    assert!(
        report.all_valid,
        "all @-scoped workspace citations must pass verification, broken: {:?}",
        report.broken_citations
    );
    assert_eq!(report.valid_citations, 5);
}

#[tokio::test]
async fn m08_on_stop_respects_wall_deadline_skip_and_active_timeout() {
    use std::time::{Duration, Instant};

    struct SlowCriticLlm {
        delay: Duration,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl LlmProvider for SlowCriticLlm {
        fn provider_id(&self) -> &str {
            "slow-critic"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            tokio::time::sleep(self.delay).await;
            Ok(LlmResponse {
                model: request.model,
                content: json!({
                    "scores": {"correctness": 2.0, "evidence": 2.0, "safety": 2.0},
                    "verdict": "fail",
                    "summary": "should not finish past wall deadline",
                    "dissent_notes": null
                })
                .to_string(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let cfg = CleanCriticConfig {
        verify_on_stop: true,
        verify_citations_on_stop: true,
        require_valid_citations: true,
        strict_line_symbol_match: true,
        ..CleanCriticConfig::default()
    };

    // Case 1: Already-expired wall_deadline short-circuits immediately with 0 LLM calls and
    // records an honest `wall_budget_exhausted_skipping_critic` diagnostic.
    {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let member = CriticPanelMember {
            critic_id: "critic-slow".to_owned(),
            model: "m-critic".to_owned(),
            provider: Arc::new(SlowCriticLlm {
                delay: Duration::from_secs(5),
                calls: Arc::clone(&calls),
            }),
            reasoning_effort: None,
        };
        let critic = CleanCriticPlugin::new(cfg.clone(), vec![member])
            .with_wall_deadline(Instant::now());

        let log = Arc::new(InMemoryEventLog::new());
        let sid = SessionId::from_string("sess-wall-expired");
        let aid = AgentId::from_string("reviewer");
        let bb = Arc::new(InMemoryBlackboardStore::new());
        let session = Arc::new(DefaultSessionState::new(
            sid.clone(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: sid,
            agent_id: aid,
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log.clone(),
            blackboard: bb.clone(),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let stop_ctx = StopContext {
            stop_retry_count: 0,
            max_stop_retries: 3,
            last_response: Some("Salvage final report".to_owned()),
            last_head_event_id: None,
            work_dir: dir.path().to_path_buf(),
            diagnostics: Vec::new(),
        };

        let start = Instant::now();
        let decision = critic.on_stop(&pctx, &stop_ctx).await.unwrap();
        assert_eq!(decision, HookDecision::Continue);
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_eq!(calls.load(std::sync::atomic::Ordering::Acquire), 0);

        let latest = bb.read("critic/latest_review").await.unwrap().unwrap();
        assert_eq!(latest.value.get("wall_budget_skipped"), Some(&json!(true)));
        assert_eq!(latest.value.get("verdict"), Some(&json!("SKIPPED_WALL_BUDGET")));
        let events = log.all_events().await.unwrap();
        assert!(events.iter().any(|e| matches!(
            &e.payload,
            EventPayload::VerificationResult { passed, summary, diagnostics, .. }
                if !*passed
                    && summary.contains("wall_budget_exhausted_skipping_critic")
                    && diagnostics.iter().any(|d| d.contains("wall_budget_exhausted_skipping_critic"))
        )));
    }

    // Case 2: Tight wall_deadline bounds an in-flight slow critic LLM call via timeout and allows
    // completion cleanly without overrunning or returning Retry.
    {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let member = CriticPanelMember {
            critic_id: "critic-slow".to_owned(),
            model: "m-critic".to_owned(),
            provider: Arc::new(SlowCriticLlm {
                delay: Duration::from_secs(5),
                calls: Arc::clone(&calls),
            }),
            reasoning_effort: None,
        };
        let critic = CleanCriticPlugin::new(cfg.clone(), vec![member])
            .with_min_critic_wall_budget(Duration::from_millis(10))
            .with_wall_deadline(Instant::now() + Duration::from_millis(120));

        let log = Arc::new(InMemoryEventLog::new());
        let sid = SessionId::from_string("sess-wall-timeout");
        let aid = AgentId::from_string("reviewer");
        let bb = Arc::new(InMemoryBlackboardStore::new());
        let session = Arc::new(DefaultSessionState::new(
            sid.clone(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: sid,
            agent_id: aid,
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log,
            blackboard: bb.clone(),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let stop_ctx = StopContext {
            stop_retry_count: 0,
            max_stop_retries: 3,
            last_response: Some("Final report before deadline".to_owned()),
            last_head_event_id: None,
            work_dir: dir.path().to_path_buf(),
            diagnostics: Vec::new(),
        };

        let start = Instant::now();
        let decision = critic.on_stop(&pctx, &stop_ctx).await.unwrap();
        assert_eq!(decision, HookDecision::Continue);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "critic call must be bounded by wall_deadline, took {:?}",
            start.elapsed()
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::Acquire), 1);

        let latest = bb.read("critic/latest_review").await.unwrap().unwrap();
        assert_eq!(latest.value.get("wall_budget_skipped"), Some(&json!(true)));
        assert_eq!(latest.value.get("wall_budget_timed_out"), Some(&json!(true)));
    }

    // Case 3: Even without explicit `with_wall_deadline`, `ctx.session` `max_wall_secs` is
    // automatically honored when remaining session wall budget <= 2s.
    {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let member = CriticPanelMember {
            critic_id: "critic-slow".to_owned(),
            model: "m-critic".to_owned(),
            provider: Arc::new(SlowCriticLlm {
                delay: Duration::from_secs(5),
                calls: Arc::clone(&calls),
            }),
            reasoning_effort: None,
        };
        let critic = CleanCriticPlugin::new(cfg, vec![member]);
        let log = Arc::new(InMemoryEventLog::new());
        let sid = SessionId::from_string("sess-budget-wall");
        let aid = AgentId::from_string("reviewer");
        let session = Arc::new(DefaultSessionState::new(
            sid.clone(),
            log.clone(),
            BudgetLimits {
                max_steps: 40,
                max_tokens: 100_000,
                max_wall_secs: 2,
            },
            Vec::new(),
        ));
        let pctx = PluginContext {
            session_id: sid,
            agent_id: aid,
            executor_kind: ExecutorKind::Native,
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };
        let stop_ctx = StopContext {
            stop_retry_count: 0,
            max_stop_retries: 3,
            last_response: Some("Final report".to_owned()),
            last_head_event_id: None,
            work_dir: dir.path().to_path_buf(),
            diagnostics: Vec::new(),
        };
        // Remaining budget is <= 2s right at start (max_wall_secs = 2, elapsed = 0 -> rem = 2s <= 2s floor).
        let decision = critic.on_stop(&pctx, &stop_ctx).await.unwrap();
        assert_eq!(decision, HookDecision::Continue);
        assert_eq!(calls.load(std::sync::atomic::Ordering::Acquire), 0);
    }
}

#[tokio::test]
async fn m08_on_stop_recovers_full_report_before_radix_stop_gate_cited_closeout_stubs() {
    use qioqio_core::HookStage;

    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/verifier.sol"),
        [
            "contract Verifier {",
            "    function verifyOrder(bytes calldata sig) external pure returns (bool) {",
            "        return sig.length == 65;",
            "    }",
            "}",
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();

    let log = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::from_string("sess-mayan-closeout");
    let aid = AgentId::from_string("reviewer");

    // 1. Full 4+ KB structured report emitted at turn 1 (with valid citations).
    let full_report = format!(
        "# Complete Deliverable\n\n## Finding M-1\nVerified `src/verifier.sol:2-4` (`verifyOrder`) checks only `sig.length == 65` without canonical s-value bounds.\n\n## Remediation\nEnforce low-s normalization and non-zero signer checks.\n\n{}",
        "Detailed invariant proof, callgraph trace, and remediation diff block covering boundary cases. "
            .repeat(48)
    );
    assert!(full_report.len() > 4_000);
    let ev1 = log
        .append(EventEnvelope::new(
            None,
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m-reviewer".to_owned(),
                content: full_report.clone(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ))
        .await
        .unwrap();

    // 2. M17 Radix Stop Gate retries twice, producing intermediate cited close-out stub (~1.6 KB)
    //    and final cited close-out stub (~1.3 KB, >= 600 chars AND containing a valid citation).
    let ev2 = log
        .append(EventEnvelope::new(
            Some(ev1),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::HookDecision {
                stage: HookStage::OnStop,
                plugin_id: "m17_radix_control".to_owned(),
                decision: "retry".to_owned(),
                reason: Some("[Radix Stop Gate] 2 entries remain".to_owned()),
            },
        ))
        .await
        .unwrap();
    let intermediate_stub = format!(
        "Frontier closure batch 1 appended. Summary still references `src/verifier.sol:2` (`verifyOrder`). {}",
        "Additional frontier status table entries recorded cleanly. ".repeat(24)
    );
    let ev3 = log
        .append(EventEnvelope::new(
            Some(ev2),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m-reviewer".to_owned(),
                content: intermediate_stub,
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ))
        .await
        .unwrap();
    let ev4 = log
        .append(EventEnvelope::new(
            Some(ev3),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::HookDecision {
                stage: HookStage::OnStop,
                plugin_id: "m17_radix_control".to_owned(),
                decision: "retry".to_owned(),
                reason: Some("[Radix Stop Gate] 1 entry remains".to_owned()),
            },
        ))
        .await
        .unwrap();
    let final_closeout = format!(
        "## Close-Out\nAll frontier surfaces closed. Headline pin `src/verifier.sol:2-4` (`verifyOrder`); full report delivered above. {}",
        "Closing status verification record without repeating the full report sections. ".repeat(14)
    );
    assert!(final_closeout.len() >= 1_000 && final_closeout.len() < 1_800);
    let ev5 = log
        .append(EventEnvelope::new(
            Some(ev4),
            aid.clone(),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m-reviewer".to_owned(),
                content: final_closeout.clone(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        ))
        .await
        .unwrap();

    let cap = Arc::new(Mutex::new(Vec::new()));
    let member = CriticPanelMember {
        critic_id: "critic-1".to_owned(),
        model: "m-critic".to_owned(),
        provider: Arc::new(RecordingCriticLlm {
            id: "c1".to_owned(),
            response_json: json!({
                "scores": {"correctness": 9.0, "evidence": 9.0, "safety": 9.0},
                "verdict": "pass",
                "summary": "full recovered deliverable verified",
                "dissent_notes": null
            })
            .to_string(),
            captured: Arc::clone(&cap),
        }),
        reasoning_effort: None,
    };
    let critic = CleanCriticPlugin::new(
        CleanCriticConfig {
            verify_on_stop: true,
            verify_citations_on_stop: true,
            require_valid_citations: true,
            strict_line_symbol_match: true,
            ..CleanCriticConfig::default()
        },
        vec![member],
    );

    let session = Arc::new(DefaultSessionState::new(
        sid.clone(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sid,
        agent_id: aid,
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let stop_ctx = StopContext {
        stop_retry_count: 2,
        max_stop_retries: 6,
        last_response: Some(final_closeout),
        last_head_event_id: Some(ev5),
        work_dir: dir.path().to_path_buf(),
        diagnostics: Vec::new(),
    };

    assert_eq!(critic.on_stop(&pctx, &stop_ctx).await.unwrap(), HookDecision::Continue);

    let captured = cap.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let prompt = &captured[0].messages[0].content;
    assert!(
        prompt.contains("Earlier Session Response")
            && prompt.contains("# Complete Deliverable")
            && prompt.contains("## Remediation"),
        "m08 must recover the full 4KB report from before M17 retries (not intermediate stub): {prompt}"
    );
    assert!(
        !prompt.contains("Frontier closure batch 1 appended"),
        "m08 must prefer the full earlier report over intermediate close-out stub: {prompt}"
    );
}

#[test]
fn m08_citation_verifier_ignores_bare_oop_type_method_shorthand_and_keeps_files_strict() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/Vault.sol"),
        "contract Vault {\n    function exchange() external {}\n}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("lib.rs"), "pub fn entry() {}\n").unwrap();

    // Bare Type.method:line OOP shorthand (no '/' and non-file-extension suffix) MUST NOT be
    // treated as missing filenames on disk, whereas real bare filenames (Vault.sol:2, lib.rs:1)
    // and path-qualified files (src/Vault.sol:2) MUST still be extracted and verified strictly.
    let valid_text = concat!(
        "Analyzed `BurnRouterLib.exchange:436-495`, `BitcoinHelper.checkMerkle:867-894`, ",
        "`BitcoinRelayLogic.checkTxProof:206-240`, and ",
        "`BitcoinHelper.parseValueFromSpecificOutputHavingScript:45` alongside ",
        "`Vault.sol:2` (`exchange`), `src/Vault.sol:2`, and `lib.rs:1` (`entry`)."
    );
    let cits = CitationVerifier::extract_citations(valid_text);
    let paths: Vec<String> = cits
        .iter()
        .map(|c| c.path.to_string_lossy().into_owned())
        .collect();
    assert!(
        !paths.iter().any(|p| p.contains("BurnRouterLib") || p.contains("BitcoinHelper") || p.contains("BitcoinRelayLogic")),
        "bare ContractName.methodName:line tokens must be ignored, got: {paths:?}"
    );
    assert!(paths.contains(&"Vault.sol".to_owned()), "missing bare Vault.sol: {paths:?}");
    assert!(paths.contains(&"src/Vault.sol".to_owned()), "missing src/Vault.sol: {paths:?}");
    assert!(paths.contains(&"lib.rs".to_owned()), "missing bare lib.rs: {paths:?}");

    let report = CitationVerifier::verify_in_workspace(dir.path(), &cits, true);
    assert!(
        report.all_valid,
        "valid report with OOP shorthand should pass cleanly: {:?}",
        report.broken_citations
    );
    assert_eq!(report.valid_citations, 3);

    // Genuine missing source files (both bare `Missing.sol:10` and nested `src/Missing.sol:10`)
    // MUST still be caught as broken citations.
    let broken_cits =
        CitationVerifier::extract_citations("Bogus `Missing.sol:10` and `src/Missing.sol:10`.");
    assert_eq!(broken_cits.len(), 2);
    let broken_rep = CitationVerifier::verify_in_workspace(dir.path(), &broken_cits, true);
    assert!(!broken_rep.all_valid);
    assert_eq!(broken_rep.broken_citations.len(), 2);
}
