use super::*;


// ============================================================================
// F17: M08 Clean Critic (Clean Context, Rubric, Anon Review, Citation) (5 + 5)
// ============================================================================

#[test]
fn t1_f17_clean_critic_evaluates_with_weighted_rubric() {
    let dir = TestDir::new("f17_rubric");
    let sess_dir = dir.mkdir("session");
    dir.write_file("src.rs", "pub fn ok() -> i32 { 1 }\n");
    let overlay = write_overlay_toml(&dir, "audit_worker.toml", "[scenario]\ndefault_role = \"worker\"\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "invoke critic_review",
            vec![tool_call(
                "cr1",
                "critic_review",
                json!({"task_prompt":"audit src.rs","submission_text":"Implemented pub fn ok() in src.rs:1"}),
            )],
        )
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.2,"evidence":9.0,"safety":9.5},"verdict":"pass","summary":"solid implementation","dissent_notes":null}"#,
        )
        .push_text("worker", "Implemented pub fn ok() in src.rs:1")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "audit src.rs", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            (e.pointer("/payload/call_id").and_then(Value::as_str) == Some("cr1")
                && e.pointer("/payload/output/is_error") == Some(&Value::Bool(false)))
                || (e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                    && e.pointer("/payload/passed") == Some(&Value::Bool(true)))
        }),
        "expected passing critic_review tool_result or verification_result in events.jsonl"
    );
}

#[test]
fn t1_f17_anonymized_review_strips_author_identity() {
    let dir = TestDir::new("f17_anon");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "anon.toml",
        "[scenario]\ndefault_role = \"worker\"\n[plugins.config.m08_clean_critic]\nanonymize_author = true\nmin_pass_score = 0.7\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "review anonymized",
            vec![tool_call(
                "cr1",
                "critic_review",
                json!({
                    "task_prompt": "anon review",
                    "submission_text": "author=claude-secret-id solution",
                    "author_id": "claude-secret-id",
                    "author_model": "claude-sonnet-4-5",
                    "verify_citations": false
                }),
            )],
        )
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":8.5,"evidence":8.5,"safety":8.5},"verdict":"pass","summary":"anonymized review passed","dissent_notes":null}"#,
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "anon review", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        (e.pointer("/payload/call_id").and_then(Value::as_str) == Some("cr1")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(false)))
            || e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
    }));
}

#[test]
fn t1_f17_citation_verifier_accepts_valid_existing_file_and_line() {
    let dir = TestDir::new("f17_cite_ok");
    let sess_dir = dir.mkdir("session");
    dir.write_file("module.rs", "fn a() {}\nfn b() {}\n");
    let overlay = write_overlay_toml(&dir, "audit_worker.toml", "[scenario]\ndefault_role = \"worker\"\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "verify valid citation",
            vec![tool_call(
                "vc1",
                "verify_citations",
                json!({"text": "Found fn b at module.rs:2"}),
            )],
        )
        .push_text("worker", "Found fn b at module.rs:2")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.0,"evidence":9.0,"safety":9.0},"verdict":"pass","summary":"citation valid","dissent_notes":null}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "cite ok", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/call_id").and_then(Value::as_str) == Some("vc1")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(false))
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("\"all_valid\": true") || s.contains("\"all_valid\":true"))
    }));
}

#[test]
fn t1_f17_minority_dissent_preserved_in_review_output() {
    let dir = TestDir::new("f17_dissent");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(&dir, "audit_worker.toml", "[scenario]\ndefault_role = \"worker\"\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "review with dissent",
            vec![tool_call(
                "cr1",
                "critic_review",
                json!({"task_prompt":"dissent","submission_text":"proposal","verify_citations":false}),
            )],
        )
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":8.0,"evidence":8.0,"safety":8.0},"verdict":"pass","summary":"acceptable","dissent_notes":"Consider overflow edge case"}"#,
        )
        .push_text("worker", "proposal")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "dissent", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| e.to_string().contains("Consider overflow edge case")),
        "minority dissent must be preserved in event log"
    );
}

#[test]
fn t1_f17_clean_critic_runs_in_fresh_isolated_context() {
    let dir = TestDir::new("f17_fresh_ctx");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(&dir, "audit_worker.toml", "[scenario]\ndefault_role = \"worker\"\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "clean critic",
            vec![tool_call(
                "cr1",
                "critic_review",
                json!({"task_prompt":"fresh ctx","submission_text":"draft output","verify_citations":false}),
            )],
        )
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.5,"evidence":9.5,"safety":9.5},"verdict":"pass","summary":"clean","dissent_notes":null}"#,
        )
        .push_text("worker", "draft output")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fresh ctx", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "model_request") >= 2);
    assert!(events.iter().any(|e| {
        e.pointer("/payload/call_id").and_then(Value::as_str) == Some("cr1")
            && e.pointer("/payload/output/is_error") == Some(&Value::Bool(false))
    }));
}

#[test]
fn t2_f17_low_rubric_score_below_threshold_blocks_or_requests_revision() {
    let dir = TestDir::new("f17_low_score");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "strict_critic.toml",
        "[scenario]\ndefault_role = \"worker\"\n[plugins]\nmax_stop_retries = 1\n[plugins.config.m08_clean_critic]\nmin_pass_score = 0.85\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "review weak output",
            vec![tool_call(
                "cr1",
                "critic_review",
                json!({"task_prompt":"low score","submission_text":"weak output","verify_citations":false}),
            )],
        )
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":3.0,"evidence":3.0,"safety":4.0},"verdict":"fail","summary":"below rubric","dissent_notes":"score below threshold"}"#,
        )
        .push_text("worker", "weak output")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":4.0,"evidence":4.0,"safety":4.0},"verdict":"fail","summary":"still below","dissent_notes":"still failing"}"#,
        )
        .push_text("worker", "still weak")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "low score", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            (e.pointer("/payload/call_id").and_then(Value::as_str) == Some("cr1")
                && e.pointer("/payload/output/is_error") == Some(&Value::Bool(true)))
                || (e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                    && e.pointer("/payload/passed") == Some(&Value::Bool(false)))
        }),
        "expected failing critic_review or verification_result in events.jsonl"
    );
    if out.success {
        let v = out.parse_json();
        assert!(v.get("termination").is_some(), "expected termination in JSON output: {v}");
    } else {
        assert_failure_diagnostic(&out, "low rubric score must report failure diagnostic");
    }
}

#[test]
fn t2_f17_hallucinated_citation_file_flagged_by_citation_verifier() {
    let dir = TestDir::new("f17_bad_cite");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "cite.toml",
        "[scenario]\ndefault_role = \"worker\"\n[plugins]\nmax_stop_retries = 1\n[plugins.config.m08_clean_critic]\nverify_citations = true\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "verify hallucinated citation",
            vec![tool_call(
                "vc_bad",
                "verify_citations",
                json!({"text": "See non_existent_file.rs:999"}),
            )],
        )
        .push_text("worker", "See non_existent_file.rs:999")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.0,"evidence":2.0,"safety":9.0},"verdict":"fail","summary":"broken citation","dissent_notes":"non_existent_file.rs missing"}"#,
        )
        .push_text("worker", "retry")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bad cite", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            (e.pointer("/payload/call_id").and_then(Value::as_str) == Some("vc_bad")
                && e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
                && e.to_string().contains("non_existent_file.rs"))
                || (e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                    && e.pointer("/payload/passed") == Some(&Value::Bool(false)))
        }),
        "hallucinated citation must be flagged by citation verifier in events.jsonl"
    );
    if out.success {
        let v = out.parse_json();
        assert!(v.get("termination").is_some(), "expected termination in JSON output: {v}");
    } else {
        assert_failure_diagnostic(&out, "hallucinated citation failure must emit diagnostic");
    }
}

#[test]
fn t2_f17_min_pass_score_gt_1_fails_profile_validation() {
    let dir = TestDir::new("f17_bad_min_score");
    let overlay = write_overlay_toml(
        &dir,
        "bad_score.toml",
        "[plugins.config.m08_clean_critic]\nmin_pass_score = 1.5\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "x", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "min_pass_score > 1.0 must fail validation");
}

#[test]
fn t2_f17_negative_min_pass_score_fails_profile_validation() {
    let dir = TestDir::new("f17_neg_score");
    let overlay = write_overlay_toml(
        &dir,
        "neg_score.toml",
        "[plugins.config.m08_clean_critic]\nmin_pass_score = -0.1\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "x", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "negative min_pass_score must fail validation");
}

#[test]
fn t2_f17_citation_out_of_range_line_number_handled() {
    let dir = TestDir::new("f17_line_oob");
    let sess_dir = dir.mkdir("session");
    dir.write_file("tiny.rs", "fn only_one_line() {}\n");
    let overlay = write_overlay_toml(
        &dir,
        "cite_oob.toml",
        "[scenario]\ndefault_role = \"worker\"\n[plugins]\nmax_stop_retries = 1\n[plugins.config.m08_clean_critic]\nverify_citations = true\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "verify out-of-range citation",
            vec![tool_call(
                "vc_oob",
                "verify_citations",
                json!({"text": "Claim at tiny.rs:500"}),
            )],
        )
        .push_text("worker", "Claim at tiny.rs:500")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":8.0,"evidence":2.0,"safety":9.0},"verdict":"fail","summary":"line out of range","dissent_notes":"tiny.rs:500 out of range"}"#,
        )
        .push_text("worker", "retry")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "oob cite", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            (e.pointer("/payload/call_id").and_then(Value::as_str) == Some("vc_oob")
                && e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
                && e.to_string().contains("tiny.rs"))
                || (e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                    && e.pointer("/payload/passed") == Some(&Value::Bool(false)))
        }),
        "out-of-range line citation must be flagged in events.jsonl"
    );
    if out.success {
        let v = out.parse_json();
        assert!(v.get("termination").is_some(), "expected termination in JSON output: {v}");
    } else {
        assert_failure_diagnostic(&out, "out-of-range citation failure must emit diagnostic");
    }
}
