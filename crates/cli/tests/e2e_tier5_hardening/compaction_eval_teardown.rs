use super::*;


#[test]
fn t5_compaction_checkpoint_persists_kept_messages_for_tree_rollback() {
    let dir = TestDir::new("t5_compact_kept");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "compact_kept.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[plugins.config.m05_context_hygiene]
compaction_message_threshold = 3
compaction_keep_recent = 2
compaction_target_tokens = 256
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "s1",
            vec![tool_call("c1", "write", json!({"path": "a.txt", "content": "1"}))],
        )
        .push_tool_calls(
            "worker",
            "s2",
            vec![tool_call("c2", "write", json!({"path": "b.txt", "content": "2"}))],
        )
        .push_text("worker", "RECENT_KEPT_ASSISTANT_MSG")
        .push_text("worker", "AFTER_COMPACT")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "turn 1", "--follow-up", "turn 2", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let ckpt = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("compaction_checkpoint"))
        .expect("expected compaction_checkpoint event");
    let kept = ckpt
        .pointer("/payload/kept_messages")
        .and_then(Value::as_array)
        .expect("compaction_checkpoint must persist kept_messages");
    assert!(!kept.is_empty(), "kept_messages must not be empty");
    assert!(
        kept.iter().any(|m| {
            m.get("content")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("s2") || s.contains("b.txt"))
        }),
        "expected kept_messages to retain recent message(s): {kept:?}"
    );

    // Also verify tree --rollback to the compaction checkpoint works cleanly
    let ckpt_id = ckpt["id"].as_str().expect("checkpoint id");
    let log_path = sess_dir.join("events.jsonl");
    let (_, tr) = HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(&log_path)
        .args(["--rollback", ckpt_id, "--json"])
        .run_json();
    assert_eq!(tr.get("head").and_then(Value::as_str), Some(ckpt_id));
}

#[test]
fn t5_eval_compare_deletion_out_md_writes_markdown_while_explicit_json_writes_json() {
    let dir = TestDir::new("t5_eval_md");
    let script = MockScriptBuilder::new()
        .push_text("worker", "done")
        .write_to(&dir, "m.json");
    let suite = EvalSuiteBuilder::new("t5-eval-md")
        .add_task(EvalTaskSpec {
            id: "t1",
            profile: "general-collab-proposal",
            model_profile: "claude",
            prompt: "done",
            mock_script: &script,
            repeats: 1,
            required_files: &[],
        })
        .write_to(&dir, "suite.json");

    let md_out = dir.child("eval_ablation.md");
    let run_md = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--compare-deletion", "--out"])
        .arg(&md_out)
        .run();
    assert!(
        run_md.success,
        "eval --compare-deletion --out eval_ablation.md failed: {}",
        run_md.stderr
    );
    let md_content = std::fs::read_to_string(&md_out).expect("read eval_ablation.md");
    assert!(
        md_content.trim_start().starts_with('#'),
        "eval_ablation.md must contain Markdown, got:\n{md_content}"
    );
    assert!(
        serde_json::from_str::<Value>(&md_content).is_err(),
        "eval_ablation.md must NOT be JSON"
    );

    // Explicit --format json must still honor JSON even if extension is .md
    let json_out = dir.child("explicit_json.md");
    let run_json = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--compare-deletion", "--format", "json", "--out"])
        .arg(&json_out)
        .run();
    assert!(run_json.success);
    let json_content = std::fs::read_to_string(&json_out).expect("read explicit_json.md");
    let parsed: Value =
        serde_json::from_str(&json_content).expect("explicit --format json must write JSON");
    assert_eq!(
        parsed.get("suite_name").and_then(Value::as_str),
        Some("t5-eval-md")
    );
}

#[test]
fn t5_native_git_worktree_error_paths_teardown_cleanly_zero_leaks() {
    let dir = TestDir::new("t5_native_wt_err_cleanup");
    dir.mkdir("reports");
    dir.write_file(".env", "SECRET_TOKEN=supersecret12345\n");
    dir.init_git_repo();

    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/wt_restricted.toml",
        r#"
[sandbox]
kind = "git_worktree"
writable_paths = ["reports"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );

    // 1. SafetyViolation on unauthorized subpath write must clean up worktree & qioqio/* branch
    let sess1 = dir.mkdir(".qioqio/sess1");
    let script1 = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "write outside",
            vec![tool_call(
                "c1",
                "write",
                json!({"path": "outside.txt", "content": "x"}),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, ".qioqio/m1.json");

    let _out1 = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "blocked write", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess1)
        .args(["--mock-script"])
        .arg(&script1)
        .arg("--json")
        .run();
    assert!(!dir.exists("outside.txt"));
    let ev1 = read_events_jsonl(&sess1.join("events.jsonl"));
    assert!(
        ev1.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
        }),
        "outside writable_paths write must record hook_decision block"
    );
    assert_clean_worktrees_and_branches(dir.path());

    // 2. Soft block on .env read must also clean up worktree & qioqio/* branch
    let sess2 = dir.mkdir(".qioqio/sess2");
    let script2 = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "read env",
            vec![tool_call("c2", "read", json!({"path": ".env"}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, ".qioqio/m2.json");

    let _out2 = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "blocked read", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess2)
        .args(["--mock-script"])
        .arg(&script2)
        .arg("--json")
        .run();
    let ev2 = read_events_jsonl(&sess2.join("events.jsonl"));
    assert!(
        ev2.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
        }),
        "sensitive .env read must record hook_decision block"
    );
    assert_clean_worktrees_and_branches(dir.path());
}

#[test]
fn t5_hybrid_external_acp_reviewer_executes_and_respects_sandbox_policy() {
    let mock_acp = mock_acp_agent_path();

    // 1. GroupDebate (general-collab-proposal) with native planner+worker and ACP reviewer
    {
        let dir = TestDir::new("t5_debate_acp_rev");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "debate_acp_rev.toml",
            &format!(
                r#"
[roles.planner]
executor = "native"

[roles.worker]
executor = "native"

[roles.reviewer]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp-reviewer"
"#,
                mock_acp.display()
            ),
        );
        let script = MockScriptBuilder::new()
            .push_text("planner", "Debate thesis")
            .push_text("worker", "Debate antithesis")
            .write_to(&dir, "m.json");

        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "general-collab-proposal", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "review debate output", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run_json();
        assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
        assert!(
            dir.exists("mock_acp_output.txt"),
            "external ACP reviewer must actually execute in group_debate"
        );
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(events.iter().any(|e| {
            e.get("agent_id").and_then(Value::as_str) == Some("reviewer")
                && e.pointer("/payload/type").and_then(Value::as_str)
                    == Some("external_agent_output")
        }));
        assert!(events.iter().any(|e| {
            e.get("agent_id").and_then(Value::as_str) == Some("reviewer")
                && e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                && e.pointer("/payload/passed") == Some(&Value::Bool(true))
        }));
    }

    // 2. OrchestratorWorker (software-dev local) with native worker and ACP reviewer
    {
        let dir = TestDir::new("t5_ow_acp_rev");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "ow_acp_rev.toml",
            &format!(
                r#"
[scenario]
topology = "orchestrator_worker"

[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.worker]
executor = "native"

[roles.reviewer]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp-reviewer"
"#,
                mock_acp.display()
            ),
        );
        let script = MockScriptBuilder::new()
            .push_text("worker", "Implemented feature")
            .write_to(&dir, "m.json");

        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "implement and review", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run_json();
        assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
        assert!(
            dir.exists("mock_acp_output.txt"),
            "external ACP reviewer must actually execute in orchestrator_worker"
        );
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(events.iter().any(|e| {
            e.get("agent_id").and_then(Value::as_str) == Some("reviewer")
                && e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                && e.pointer("/payload/passed") == Some(&Value::Bool(true))
        }));
    }

    // 3. Fail-closed on read-only code-audit profile when external ACP reviewer is configured
    {
        let dir = TestDir::new("t5_ro_acp_rev_blocked");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "ro_acp_rev.toml",
            &format!(
                r#"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.worker]
executor = "native"

[roles.reviewer]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp-reviewer"
"#,
                mock_acp.display()
            ),
        );
        let script = MockScriptBuilder::new()
            .push_text("worker", "audit findings")
            .write_to(&dir, "m.json");

        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "audit", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert_failure_diagnostic(
            &out,
            "read-only code-audit must fail closed when external ACP reviewer cannot be confined",
        );
        assert!(!dir.exists("mock_acp_output.txt"));
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(events.iter().any(|e| {
            e.get("agent_id").and_then(Value::as_str) == Some("reviewer")
                && e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
        }));
    }
}

#[test]
fn t5_detached_head_worktree_base_branch_head_auto_merges_cleanly() {
    let dir = TestDir::new("t5_detached_head_wt");
    let sess_dir = dir.mkdir(".qioqio/session");
    dir.init_git_repo();
    let _ = git_stdout(dir.path(), &["checkout", "--detach", "HEAD"]);

    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/detached.toml",
        r#"
[sandbox]
kind = "git_worktree"
worktree_auto_merge = true

[plugins.config.m06_sandbox_isolation]
worktree_base_branch = "HEAD"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "write in detached worktree",
            vec![tool_call(
                "c1",
                "write",
                json!({"path": "detached_ok.txt", "content": "merged on detached head\n"}),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, ".qioqio/m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "write detached_ok.txt", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    assert_eq!(
        dir.read_file("detached_ok.txt"),
        "merged on detached head\n"
    );
    assert_clean_worktrees_and_branches(dir.path());
}
