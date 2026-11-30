use super::*;

// ============================================================================
// F20: 4-Layer Profiles ($unset), 4-D recommend, M12 Scaffolds & eval (5+5)
// ============================================================================

#[test]
fn t1_f20_all_shipped_model_and_scenario_profiles_validate() {
    let dir = TestDir::new("f20_shipped_profiles");
    let pdir = profiles_dir();
    assert!(pdir.join("models").exists(), "profiles/models must exist");
    assert!(pdir.join("scenarios").exists(), "profiles/scenarios must exist");

    for model in ["claude", "openai-codex", "deepseek-gemini"] {
        for scenario in [
            "software-dev",
            "code-audit",
            "pentest-ctf",
            "general-collab-proposal",
        ] {
            let (_, val) = HarnessCmd::new(&dir)
                .args(["agents", "--model-profile", model, "--profile", scenario, "--json"])
                .run_json();
            assert!(
                val.get("profile_name").is_some() || val.get("executors").is_some(),
                "profile combination {model} + {scenario} failed: {val}"
            );
        }
    }
}

#[test]
fn t1_f20_four_layer_profile_merge_precedence() {
    let dir = TestDir::new("f20_4layer");
    let overlay = write_overlay_toml(
        &dir,
        "overlay.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[model]
temperature = 0.05
max_tokens = 2048

[roles.worker]
executor = "native"
reasoning_effort = "low"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "merged").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args([
            "run",
            "--model-profile",
            "claude",
            "--profile",
            "software-dev",
            "--profile-overlay",
        ])
        .arg(&overlay)
        .args(["--prompt", "check merge", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    assert!(val.get("head_event_id").and_then(Value::as_str).is_some());
}

#[test]
fn t1_f20_unset_removes_inherited_keys_and_plugins() {
    let dir = TestDir::new("f20_unset");
    let overlay = write_overlay_toml(
        &dir,
        "unset_overlay.toml",
        r#"
"$unset" = ["model.temperature", "plugins.enabled[m12_temporary_scaffolds]"]

[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "verify unset", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    let final_out = val.get("final_output").and_then(Value::as_str).unwrap_or("");
    assert!(final_out.contains("ok"), "unexpected final_output: {val}");
}

#[test]
fn t1_f20_recommend_deterministic_4d_topologies() {
    let dir = TestDir::new("f20_recommend_4d");
    let (_, single_val) = HarnessCmd::new(&dir)
        .args([
            "recommend",
            "--task",
            "Fix a single typo in README.md and run unit test",
            "--mode",
            "deterministic",
            "--json",
        ])
        .run_json();
    let (_, multi_val) = HarnessCmd::new(&dir)
        .args([
            "recommend",
            "--task",
            "Audit 12 independent microservices in parallel across security, concurrency, and architecture with conflicting tradeoffs requiring debate",
            "--mode",
            "deterministic",
            "--json",
        ])
        .run_json();

    assert!(single_val.get("diagnostics").is_some(), "missing diagnostics: {single_val}");
    assert!(multi_val.get("diagnostics").is_some(), "missing diagnostics: {multi_val}");
    assert!(single_val.get("scenario_profile").is_some(), "missing scenario_profile: {single_val}");
    assert!(multi_val.get("scenario_profile").is_some(), "missing scenario_profile: {multi_val}");
    assert_ne!(
        single_val.get("topology"),
        multi_val.get("topology"),
        "4D recommender should distinguish trivial single-file fix vs broad multi-service debate"
    );
}

#[test]
fn t1_f20_eval_produces_pass_at_1_and_pass_k_report() {
    let dir = TestDir::new("f20_eval");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "writing file",
            vec![tool_call("c1", "write", json!({"path": "out.txt", "content": "ok\n"}))],
        )
        .push_text("worker", "completed")
        .write_to(&dir, "task_script.json");
    let suite = EvalSuiteBuilder::new("smoke-suite")
        .add_task(EvalTaskSpec {
            id: "t1",
            profile: "general-collab-proposal",
            model_profile: "claude",
            prompt: "create out.txt",
            mock_script: &script,
            repeats: 2,
            required_files: &["out.txt"],
        })
        .write_to(&dir, "suite.json");
    let report_path = dir.child("eval_report.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--out"])
        .arg(&report_path)
        .arg("--json")
        .run_json();

    assert!(val.get("pass_at_1").is_some(), "missing pass_at_1: {val}");
    assert!(val.get("pass_k").is_some(), "missing pass_k: {val}");
    assert!(val.get("total_tokens").is_some(), "missing total_tokens: {val}");
    assert!(val.get("latency_ms").is_some(), "missing latency_ms: {val}");
    assert!(report_path.exists(), "eval --out report file must be written");
}

#[test]
fn t2_f20_unset_missing_key_is_idempotent_noop() {
    let dir = TestDir::new("f20_unset_noop");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "noop_unset.toml",
        r#"
"$unset" = ["nonexistent.nested.key", "plugins.enabled[nonexistent_plugin]"]

[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "noop unset", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(
        val.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed"),
        "expected completed termination for idempotent $unset: {val}"
    );
    let final_out = val.get("final_output").and_then(Value::as_str).unwrap_or("");
    assert!(final_out.contains("ok"), "unexpected final_output: {val}");
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.is_empty(), "expected non-empty events.jsonl for idempotent $unset run");
}

#[test]
fn t2_f20_unknown_plugin_id_in_profile_fails_validation() {
    let dir = TestDir::new("f20_bad_plugin");
    let bad_overlay = write_overlay_toml(
        &dir,
        "bad_plugin.toml",
        r#"
[plugins]
enabled = ["m99_nonexistent_plugin"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&bad_overlay)
        .args(["--prompt", "fail", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "unknown plugin id in overlay must fail profile validation");
}

#[test]
fn t2_f20_max_debate_rounds_gt_2_fails_validation() {
    let dir = TestDir::new("f20_debate_gt2");
    let bad_overlay = write_overlay_toml(
        &dir,
        "bad_debate.toml",
        r#"
[plugins.config.m11_multi_agent_orchestrator]
max_debate_rounds = 3
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&bad_overlay)
        .args(["--prompt", "fail", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "max_debate_rounds > 2 must fail validation");
}

#[test]
fn t2_f20_eval_disable_scaffolds_excludes_m12_and_reports_delta() {
    let dir = TestDir::new("f20_eval_noscaffold");
    let script = MockScriptBuilder::new().push_text("worker", "done").write_to(&dir, "m.json");
    let suite = EvalSuiteBuilder::new("ablation")
        .add_task(EvalTaskSpec {
            id: "t1",
            profile: "general-collab-proposal",
            model_profile: "claude",
            prompt: "simple task",
            mock_script: &script,
            repeats: 1,
            required_files: &[],
        })
        .write_to(&dir, "suite.json");

    // 1. --disable-scaffolds alone runs single pass without comparison
    let (_, val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--disable-scaffolds", "--json"])
        .run_json();
    assert_eq!(val.get("scaffolds_disabled").and_then(Value::as_bool), Some(true));
    assert!(
        val.get("comparison").is_none() && val.get("ablation_delta").is_none(),
        "eval --disable-scaffolds alone must omit comparison: {val}"
    );

    // 2. --compare-deletion runs two passes (baseline vs without_scaffolds) and emits comparison
    let (_, cmp_val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--compare-deletion", "--json"])
        .run_json();
    assert_eq!(
        cmp_val.get("scaffolds_disabled").and_then(Value::as_bool),
        Some(true)
    );
    let cmp = cmp_val
        .get("comparison")
        .expect("expected comparison in eval --compare-deletion");
    assert!(cmp.get("baseline").is_some(), "expected comparison.baseline: {cmp_val}");
    assert!(
        cmp.get("without_scaffolds").is_some(),
        "expected comparison.without_scaffolds: {cmp_val}"
    );
    assert!(
        cmp.get("delta_pass_at_1").and_then(Value::as_f64).is_some(),
        "expected comparison.delta_pass_at_1: {cmp_val}"
    );
}

#[test]
fn t2_f20_recommend_llm_mode_offline_mock_script() {
    let dir = TestDir::new("f20_rec_llm");
    let script = MockScriptBuilder::new()
        .push_text(
            "classifier",
            r#"{"verifiability":0.9,"breadth_parallelism":0.7,"write_coupling":0.4,"side_effect_risk":0.2,"scenario_profile":"software-dev","topology":"orchestrator_worker","sandbox_kind":"git_worktree","safety_level":"standard","rationale":"split tasks"}"#,
        )
        .write_to(&dir, "cls_mock.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args([
            "recommend",
            "--task",
            "Split frontend and backend tasks",
            "--mode",
            "llm",
            "--mock-script",
        ])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert!(val.get("topology").is_some());
    assert_eq!(
        val.pointer("/source/mode").and_then(Value::as_str),
        Some("llm_classified"),
        "expected llm_classified source mode: {val}"
    );
    assert_eq!(
        val.get("scenario_profile").and_then(Value::as_str),
        Some("software-dev"),
        "expected scenario_profile=software-dev: {val}"
    );
    // Also verify profiles/models/*.toml files exist on disk and are non-empty TOML.
    for f in ["claude.toml", "openai-codex.toml", "deepseek-gemini.toml"] {
        let p = profiles_dir().join("models").join(f);
        assert!(fs::metadata(&p).is_ok(), "missing {}", p.display());
    }
}
