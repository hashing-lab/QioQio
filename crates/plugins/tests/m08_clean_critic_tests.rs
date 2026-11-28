use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore, BudgetLimits,
    CoreResult, DefaultSessionState, ExecutorKind, FinishReason, HarnessPlugin, HookDecision,
    InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse, PluginContext,
    ReasoningEffort, SessionId, StopContext, TokenUsage,
};
use qioqio_plugins::m08_clean_critic::{
    CitationVerifier, CleanCriticConfig, CleanCriticOptions, CleanCriticPlugin, CriticPanelMember,
    DevilsAdvocateVerifier, FalsificationTarget, PanelDevilsAdvocateVerifier, ReviewArtifact,
    ReviewVerdict,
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
