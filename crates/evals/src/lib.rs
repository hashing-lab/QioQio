//! Offline ablation evaluation and Bitter Lesson Deletion Test runner.
//!
//! Two families of suites run through the same [`EvalRunner`]:
//!
//! * the original scaffolds/Deletion-Test suites (`Pass@1`, `pass^k`, required files), and
//! * Solidity audit suites whose tasks reference a built benchmark case. Each audit trial is
//!   seeded from the case workspace, verified by the Detect ([`audit`]) and Patch
//!   ([`audit_patch`]) verifiers with `forge`, and costed from its `events.jsonl`
//!   ([`trajectory`]). Suites that declare `skill_ablation` run every skill variant in an
//!   isolated child process and rank them with the GEPA comparator ([`gepa`]).

pub mod ablation;
pub mod audit;
pub mod audit_patch;
pub mod error;
pub mod forge;
pub mod gepa;
pub mod orchestrator;
pub mod report;
pub mod rescore;
pub mod runner;
pub mod suite;
pub mod trajectory;
pub mod workspace;

pub use ablation::{AblationVariant, SkillAblationReport, TaskAuditRow};
pub use audit::{AuditCase, AuditFinding, CaseLabel, DetectOutcome, RootCause};
pub use audit_patch::{PatchOutcome, verify_patch};
pub use error::{EvalError, EvalResult};
pub use gepa::{CandidateMetrics, GepaComparison, compare as gepa_compare, dominates};
pub use report::{
    AblationComparison, AblationSummary, AuditSuiteSummary, AuditTrialSummary, EvalSuiteReport,
    EvalTaskReport, EvalTrialReport, compute_audit_summary, compute_pass_metrics,
};
pub use runner::{
    EvalRunOptions, EvalRunner, EvalTrialExecutor, EvalTrialOutcome, EvalTrialRequest,
};
pub use suite::{
    CURRENT_EVAL_SCHEMA_VERSION, EvalExpected, EvalSuiteManifest, EvalTaskManifest,
    ExpectedTrajectoryEvent, MockErrorKind, MockErrorSpec, MockResponseSpec, MockScript,
    MockToolCallSpec, MockTurn, MockTurnAction, SkillAblationSpec, SkillVariant,
};
pub use trajectory::TrajectoryStats;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;

    use super::*;

    struct TestExecutor {
        calls: AtomicUsize,
        create_files: HashMap<String, Vec<String>>,
        fail_when_scaffolds_disabled: bool,
    }

    #[async_trait]
    impl EvalTrialExecutor for TestExecutor {
        async fn run_trial(&self, req: EvalTrialRequest) -> EvalResult<EvalTrialOutcome> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if let Some(files) = self.create_files.get(&req.task_id) {
                for rel in files {
                    let target = req.work_dir.join(rel);
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(target, "generated\n")?;
                }
            }
            let verified = !(req.disable_scaffolds && self.fail_when_scaffolds_disabled);
            Ok(EvalTrialOutcome {
                verified,
                total_tokens: if req.disable_scaffolds { 80 } else { 100 },
                latency_ms: if req.disable_scaffolds { 10 } else { 15 },
                termination_kind: "completed".to_owned(),
                error: None,
            })
        }
    }

    #[test]
    fn pass_metrics_compute_expected_values() {
        let (p1, pk) = compute_pass_metrics(2, 1);
        assert!((p1 - 0.5).abs() < 1e-9);
        assert!((pk - 0.25).abs() < 1e-9);

        let (p1_all, pk_all) = compute_pass_metrics(3, 3);
        assert!((p1_all - 1.0).abs() < 1e-9);
        assert!((pk_all - 1.0).abs() < 1e-9);

        let (p1_zero, pk_zero) = compute_pass_metrics(0, 0);
        assert_eq!(p1_zero, 0.0);
        assert_eq!(pk_zero, 0.0);
    }

    #[test]
    fn manifest_and_mock_script_parsing_and_validation() {
        let raw_script = r#"{
            "schema_version": 1,
            "turns": [
                {
                    "role": "worker",
                    "action": "response",
                    "response": {
                        "model": "mock-model",
                        "content": "ok",
                        "tool_calls": [],
                        "usage": {"input_tokens": 10, "output_tokens": 5},
                        "finish_reason": "stop"
                    }
                },
                {
                    "role": "worker",
                    "action": "error",
                    "error": {
                        "kind": "transient_rate_limit",
                        "code": 429,
                        "message": "[transient:429] slow down"
                    }
                }
            ]
        }"#;
        let script = MockScript::from_json_str(raw_script, "script.json").unwrap();
        assert_eq!(script.turns.len(), 2);
        assert_eq!(script.turns[0].action, MockTurnAction::Response);
        assert_eq!(
            script.turns[1].error.as_ref().unwrap().kind,
            MockErrorKind::TransientRateLimit
        );

        let bad_suite = r#"{"schema_version":1,"suite_name":"empty","tasks":[]}"#;
        assert!(EvalSuiteManifest::from_json_str(bad_suite, "bad.json").is_err());
    }

    #[tokio::test]
    async fn runner_isolates_repeats_and_computes_ablation_comparison() {
        let suite = EvalSuiteManifest {
            schema_version: 1,
            suite_name: "ablation-unit".to_owned(),
            source: None,
            skill_ablation: None,
            tasks: vec![EvalTaskManifest {
                id: "t1".to_owned(),
                profile: "software-dev".to_owned(),
                model_profile: Some("claude".to_owned()),
                profile_overlay: None,
                prompt: "build out.txt".to_owned(),
                mock_script: None,
                repeats: 2,
                audit: None,
                expected: EvalExpected {
                    must_pass_verification: true,
                    required_files: vec!["out.txt".to_owned()],
                    ..EvalExpected::default()
                },
            }],
        };

        let mut files = HashMap::new();
        files.insert("t1".to_owned(), vec!["out.txt".to_owned()]);
        let executor = Arc::new(TestExecutor {
            calls: AtomicUsize::new(0),
            create_files: files,
            fail_when_scaffolds_disabled: true,
        });

        let runner = EvalRunner::new(executor.clone());
        let report = runner
            .run_suite(
                &suite,
                EvalRunOptions {
                    disable_scaffolds: true,
                    compare_deletion: true,
                },
            )
            .await
            .unwrap();

        // 2 repeats baseline + 2 repeats without scaffolds = 4 trials
        assert_eq!(executor.calls.load(Ordering::Relaxed), 4);
        assert!(report.scaffolds_disabled);
        assert_eq!(report.pass_at_1, 0.0);
        assert_eq!(report.pass_k, 0.0);
        assert_eq!(report.total_tokens, 160);

        let cmp = report.comparison.expect("comparison must be present");
        assert!((cmp.baseline.pass_at_1 - 1.0).abs() < 1e-9);
        assert!((cmp.without_scaffolds.pass_at_1 - 0.0).abs() < 1e-9);
        assert!((cmp.delta_pass_at_1 + 1.0).abs() < 1e-9);
        assert_eq!(cmp.delta_tokens, -40);
        assert!(report.to_markdown().contains("Deletion Test Comparison"));
    }

    #[tokio::test]
    async fn runner_detects_missing_required_files_per_repeat() {
        let suite = EvalSuiteManifest {
            schema_version: 1,
            suite_name: "missing-file".to_owned(),
            source: None,
            skill_ablation: None,
            tasks: vec![EvalTaskManifest {
                id: "t-miss".to_owned(),
                profile: "software-dev".to_owned(),
                model_profile: None,
                profile_overlay: None,
                prompt: "do work".to_owned(),
                mock_script: None,
                repeats: 2,
                audit: None,
                expected: EvalExpected {
                    must_pass_verification: true,
                    required_files: vec!["never_created.txt".to_owned()],
                    ..EvalExpected::default()
                },
            }],
        };

        let executor = Arc::new(TestExecutor {
            calls: AtomicUsize::new(0),
            create_files: HashMap::new(),
            fail_when_scaffolds_disabled: false,
        });
        let runner = EvalRunner::new(executor);
        let report = runner
            .run_suite(&suite, EvalRunOptions::default())
            .await
            .unwrap();
        assert!(!report.scaffolds_disabled);
        assert_eq!(report.pass_at_1, 0.0);
        assert_eq!(
            report.tasks[0].trials[0].missing_files,
            vec!["never_created.txt".to_owned()]
        );
    }

    #[tokio::test]
    async fn runner_disable_scaffolds_without_compare_deletion_runs_single_pass() {
        let suite = EvalSuiteManifest {
            schema_version: 1,
            suite_name: "single-pass-no-scaffolds".to_owned(),
            source: None,
            skill_ablation: None,
            tasks: vec![EvalTaskManifest {
                id: "t1".to_owned(),
                profile: "software-dev".to_owned(),
                model_profile: Some("claude".to_owned()),
                profile_overlay: None,
                prompt: "build out.txt".to_owned(),
                mock_script: None,
                repeats: 2,
                audit: None,
                expected: EvalExpected {
                    must_pass_verification: true,
                    required_files: vec!["out.txt".to_owned()],
                    ..EvalExpected::default()
                },
            }],
        };

        let mut files = HashMap::new();
        files.insert("t1".to_owned(), vec!["out.txt".to_owned()]);
        let executor = Arc::new(TestExecutor {
            calls: AtomicUsize::new(0),
            create_files: files,
            fail_when_scaffolds_disabled: true,
        });

        let runner = EvalRunner::new(executor.clone());
        let report = runner
            .run_suite(
                &suite,
                EvalRunOptions {
                    disable_scaffolds: true,
                    compare_deletion: false,
                },
            )
            .await
            .unwrap();

        assert_eq!(executor.calls.load(Ordering::Relaxed), 2);
        assert!(report.scaffolds_disabled);
        assert!(report.comparison.is_none());
        assert!(!report.to_markdown().contains("Deletion Test Comparison"));
    }

    #[tokio::test]
    async fn runner_compare_deletion_without_disable_scaffolds_flag_runs_two_passes() {
        let suite = EvalSuiteManifest {
            schema_version: 1,
            suite_name: "compare-deletion-only".to_owned(),
            source: None,
            skill_ablation: None,
            tasks: vec![EvalTaskManifest {
                id: "t1".to_owned(),
                profile: "software-dev".to_owned(),
                model_profile: Some("claude".to_owned()),
                profile_overlay: None,
                prompt: "build out.txt".to_owned(),
                mock_script: None,
                repeats: 2,
                audit: None,
                expected: EvalExpected {
                    must_pass_verification: true,
                    required_files: vec!["out.txt".to_owned()],
                    ..EvalExpected::default()
                },
            }],
        };

        let mut files = HashMap::new();
        files.insert("t1".to_owned(), vec!["out.txt".to_owned()]);
        let executor = Arc::new(TestExecutor {
            calls: AtomicUsize::new(0),
            create_files: files,
            fail_when_scaffolds_disabled: true,
        });

        let runner = EvalRunner::new(executor.clone());
        let report = runner
            .run_suite(
                &suite,
                EvalRunOptions {
                    disable_scaffolds: false,
                    compare_deletion: true,
                },
            )
            .await
            .unwrap();

        assert_eq!(executor.calls.load(Ordering::Relaxed), 4);
        assert!(report.scaffolds_disabled);
        let cmp = report
            .comparison
            .as_ref()
            .expect("comparison must be present");
        assert!((cmp.baseline.pass_at_1 - 1.0).abs() < 1e-9);
        assert!((cmp.without_scaffolds.pass_at_1 - 0.0).abs() < 1e-9);
        assert!((cmp.delta_pass_at_1 + 1.0).abs() < 1e-9);
        assert_eq!(cmp.delta_tokens, -40);
        assert!(report.to_markdown().contains("Deletion Test Comparison"));
    }
}
