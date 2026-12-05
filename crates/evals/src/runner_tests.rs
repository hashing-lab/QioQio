//! Unit tests for the trial runner ([`crate::runner`]).

use super::*;
use crate::suite::EvalExpected;
use std::sync::atomic::AtomicUsize;

fn audit_task(case: &str) -> EvalTaskManifest {
    EvalTaskManifest {
        id: "t-audit".to_owned(),
        profile: "code-audit".to_owned(),
        model_profile: None,
        profile_overlay: None,
        prompt: "audit".to_owned(),
        mock_script: None,
        repeats: 1,
        expected: EvalExpected {
            must_pass_verification: false,
            ..EvalExpected::default()
        },
        audit: Some(AuditCaseRef {
            case: case.to_owned(),
        }),
    }
}

/// A case whose oracle hard-codes a root cause at a known contract/function.
fn build_case(root: &Path, findings_json: Option<&str>) -> (PathBuf, AuditCase) {
    let case_dir = root.join("p_case");
    let workspace = case_dir.join("workspace");
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(
        workspace.join("src/v.sol"),
        "contract V { function go() external {} }",
    )
    .unwrap();
    let oracle = AuditCase {
        case_id: "p_case".to_owned(),
        label: CaseLabel::Vulnerable,
        mechanism: "access_control".to_owned(),
        title: String::new(),
        root_causes: vec![crate::audit::RootCause {
            contract: "V".to_owned(),
            function: "go".to_owned(),
            file: Some("src/v.sol".to_owned()),
            line_start: None,
            line_end: None,
        }],
        exploit_tests: vec![],
        regression_tests: vec![],
        hardening: vec![],
        workspace_sha256: Default::default(),
    };
    std::fs::create_dir_all(case_dir.join("oracle")).unwrap();
    std::fs::write(
        case_dir.join("oracle/case.json"),
        serde_json::to_string(&oracle).unwrap(),
    )
    .unwrap();
    if let Some(json) = findings_json {
        std::fs::write(workspace.join(crate::audit::FINDINGS_FILE), json).unwrap();
    }
    (case_dir, oracle)
}

struct NoopExecutor {
    calls: AtomicUsize,
}

#[async_trait]
impl EvalTrialExecutor for NoopExecutor {
    async fn run_trial(&self, req: EvalTrialRequest) -> EvalResult<EvalTrialOutcome> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::fs::write(req.session_dir.join("events.jsonl"), "").unwrap();
        Ok(EvalTrialOutcome {
            verified: false,
            total_tokens: 7,
            latency_ms: 1,
            termination_kind: "completed".to_owned(),
            error: None,
        })
    }
}

#[tokio::test]
async fn audit_trial_is_seeded_and_judged_by_the_verifier() {
    let root = crate::workspace::TempWorkspace::new("runner").unwrap();
    let (case_dir, oracle) = build_case(root.path(), None);
    assert_eq!(oracle.root_causes.len(), 1);
    assert!(case_dir.join("workspace/src/v.sol").is_file());

    struct ReportingExecutor;

    #[async_trait]
    impl EvalTrialExecutor for ReportingExecutor {
        async fn run_trial(&self, req: EvalTrialRequest) -> EvalResult<EvalTrialOutcome> {
            std::fs::write(
                req.work_dir.join(crate::audit::FINDINGS_FILE),
                r#"{"findings":[{"severity":"high","contract":"V","function":"go"}]}"#,
            )
            .unwrap();
            Ok(EvalTrialOutcome {
                verified: false,
                total_tokens: 9,
                latency_ms: 1,
                termination_kind: "completed".to_owned(),
                error: None,
            })
        }
    }

    let runner = EvalRunner::new(Arc::new(ReportingExecutor));
    let context = TrialContext {
        variant: Some("candidate".to_owned()),
        artifact_dir: Some(root.subdir("artifacts").unwrap()),
        bench_dir: Some(root.path().to_path_buf()),
    };
    let report = runner
        .run_task(&audit_task("p_case"), false, &context)
        .await
        .unwrap();
    let trial = &report.trials[0];
    let audit = trial.audit.as_ref().unwrap();
    assert!(audit.detect.root_cause_hit);
    assert!(
        !audit.solve_passed,
        "vulnerable cases also need an accepted patch"
    );
    assert_eq!(report.case.as_deref(), Some("p_case"));
    let artifacts = context
        .artifact_dir
        .clone()
        .unwrap()
        .join("candidate/t-audit__r1");
    assert!(artifacts.join(crate::audit::FINDINGS_FILE).is_file());
    assert!(artifacts.join("src_after/v.sol").is_file());
    assert!(artifacts.join("trial.json").is_file());
}

/// Fails with the given error on the first attempt, succeeds afterwards.
struct FlakyExecutor {
    calls: AtomicUsize,
    message: &'static str,
}

#[async_trait]
impl EvalTrialExecutor for FlakyExecutor {
    async fn run_trial(&self, req: EvalTrialRequest) -> EvalResult<EvalTrialOutcome> {
        std::fs::write(req.session_dir.join("events.jsonl"), "").unwrap();
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(EvalError::Execution(self.message.to_owned()));
        }
        Ok(EvalTrialOutcome {
            verified: true,
            total_tokens: 3,
            latency_ms: 1,
            termination_kind: "completed".to_owned(),
            error: None,
        })
    }
}

#[tokio::test]
async fn transient_infrastructure_errors_are_retried_on_a_fresh_work_tree() {
    let root = crate::workspace::TempWorkspace::new("runner-retry").unwrap();
    let (case_dir, _) = build_case(root.path(), None);
    assert!(case_dir.join("workspace/src/v.sol").is_file());
    let context = TrialContext {
        bench_dir: Some(root.path().to_path_buf()),
        ..TrialContext::default()
    };
    // The harness tags rate limits and timeouts itself ...
    let tagged = Arc::new(FlakyExecutor {
        calls: AtomicUsize::new(0),
        message: "model error: [transient:429] rate limited",
    });
    let runner = EvalRunner::new(tagged.clone()).with_infra_backoff(Duration::from_millis(1));
    let report = runner
        .run_task(&audit_task("p_case"), false, &context)
        .await
        .unwrap();
    assert_eq!(
        report.trials[0].attempts, 2,
        "one retry after a transient failure"
    );
    assert_eq!(tagged.calls.load(Ordering::SeqCst), 2);

    // ... while a truncated provider body only carries the adapter's generic wrapper.
    let untagged = Arc::new(FlakyExecutor {
        calls: AtomicUsize::new(0),
        message: "model error: Error while generating a ChatResponse (truncated body)",
    });
    let runner = EvalRunner::new(untagged.clone()).with_infra_backoff(Duration::from_millis(1));
    let report = runner
        .run_task(&audit_task("p_case"), false, &context)
        .await
        .unwrap();
    assert_eq!(
        report.trials[0].attempts, 2,
        "untagged provider failures retry too"
    );
}

#[tokio::test]
async fn non_transient_errors_are_not_retried() {
    let executor = Arc::new(NoopExecutor {
        calls: AtomicUsize::new(0),
    });
    let runner = EvalRunner::new(executor.clone());
    let mut task = audit_task("ghost");
    task.audit = None;
    task.expected.must_pass_verification = false;
    runner
        .run_task(&task, false, &TrialContext::default())
        .await
        .unwrap();
    assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn missing_case_directory_is_a_reported_error() {
    let root = crate::workspace::TempWorkspace::new("runner-missing").unwrap();
    let runner = EvalRunner::new(Arc::new(NoopExecutor {
        calls: AtomicUsize::new(0),
    }));
    let context = TrialContext {
        bench_dir: Some(root.path().to_path_buf()),
        ..TrialContext::default()
    };
    let err = runner
        .run_task(&audit_task("ghost"), false, &context)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("cannot read audit case oracle"),
        "{err}"
    );
}

#[tokio::test]
async fn tasks_without_audit_reference_keep_legacy_pass_logic() {
    let root = crate::workspace::TempWorkspace::new("runner-legacy").unwrap();
    let mut task = audit_task("p_case");
    task.audit = None;
    task.expected.must_pass_verification = true;
    let runner = EvalRunner::new(Arc::new(NoopExecutor {
        calls: AtomicUsize::new(0),
    }));
    let report = runner
        .run_task(&task, false, &TrialContext::default())
        .await
        .unwrap();
    // NoopExecutor reports verified=false, so the legacy path fails the trial.
    assert!(!report.trials[0].passed);
    assert!(report.trials[0].audit.is_none());
    assert!(report.case.is_none());
    let _ = root.path();
}
