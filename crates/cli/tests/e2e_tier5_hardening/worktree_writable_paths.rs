use super::*;


#[test]
fn t5_hybrid_acp_git_worktree_isolates_and_runs_m07_without_merging_on_failure() {
    let dir = TestDir::new("t5_hybrid_wt_fail");
    let sess_dir = dir.mkdir(".qioqio/session");
    dir.write_file("src/main.rs", "fn main() { println!(\"original\"); }\n");
    dir.init_git_repo();

    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/hybrid_wt_fail.toml",
        &format!(
            r#"
[scenario]
topology = "orchestrator_worker"

[sandbox]
kind = "git_worktree"
worktree_auto_merge = false

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = ["false"]

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "mutate inside worktree", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run();

    assert_failure_diagnostic(
        &out,
        "hybrid ACP worker with failing M07 stop_verify_commands must fail",
    );
    let val = out.parse_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(false));
    assert!(
        !dir.exists("mock_acp_output.txt"),
        "external ACP worker in git_worktree with worktree_auto_merge=false must NOT mutate main workspace"
    );
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                && e.pointer("/payload/verifier").and_then(Value::as_str)
                    == Some("m07_deterministic_verifier")
                && e.pointer("/payload/passed") == Some(&Value::Bool(false))
        }),
        "expected failed M07 VerificationResult event in events.jsonl"
    );
}

#[test]
fn t5_hybrid_acp_git_worktree_m07_passes_and_auto_merges() {
    let dir = TestDir::new("t5_hybrid_wt_pass");
    let sess_dir = dir.mkdir(".qioqio/session");
    dir.write_file("README.md", "# clean\n");
    dir.init_git_repo();

    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/hybrid_wt_pass.toml",
        &format!(
            r#"
[scenario]
topology = "orchestrator_worker"

[sandbox]
kind = "git_worktree"
worktree_auto_merge = true

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = ["test -f mock_acp_output.txt"]

[roles.planner]
executor = "native"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let script = MockScriptBuilder::new()
        .push_text("planner", "delegate file_mutation to ACP worker")
        .write_to(&dir, ".qioqio/m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "produce mock_acp_output.txt", "--workdir"])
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
        "passing M07 + worktree_auto_merge=true must merge mock_acp_output.txt into main repo"
    );
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
            && e.pointer("/payload/verifier").and_then(Value::as_str)
                == Some("m07_deterministic_verifier")
            && e.pointer("/payload/passed") == Some(&Value::Bool(true))
    }));
}

#[test]
fn t5_hybrid_acp_and_cli_fail_closed_on_read_only_local_and_docker() {
    let mock_acp = mock_acp_agent_path();

    for topology in ["orchestrator_worker", "blackboard_swarm"] {
        let dir = TestDir::new(&format!("t5_ro_{topology}"));
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "ro_acp.toml",
            &format!(
                r#"
[scenario]
topology = "{topology}"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
"#,
                mock_acp.display()
            ),
        );

        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "should be blocked", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run();

        assert_failure_diagnostic(
            &out,
            &format!("code-audit read_only_rootfs must fail closed for ACP worker in {topology}"),
        );
        assert!(
            !dir.exists("mock_acp_output.txt"),
            "external ACP worker must never run or mutate read-only workspace in {topology}"
        );
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            count_payload_type(&events, "hook_decision") >= 1,
            "expected M06 HookDecision block event in {topology}"
        );
    }

    // Single topology + generic_cli in read-only local must also fail closed
    {
        let dir = TestDir::new("t5_ro_single_cli");
        let overlay = write_overlay_toml(
            &dir,
            "ro_cli.toml",
            r#"
[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "generic_cli"
cli_command = "sh"
cli_args = ["-c", "echo HACKED > mutated.txt"]
"#,
        );
        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "mutate", "--workdir"])
            .arg(dir.path())
            .run();
        assert_failure_diagnostic(&out, "single generic_cli in read-only local must fail closed");
        assert!(!dir.exists("mutated.txt"));
    }

    // Docker sandbox with external ACP worker must fail closed rather than run unconfined on host
    {
        let dir = TestDir::new("t5_docker_acp");
        let overlay = write_overlay_toml(
            &dir,
            "docker_acp.toml",
            &format!(
                r#"
[sandbox]
kind = "docker"
docker_image = "alpine:3.20"

[scenario]
topology = "orchestrator_worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
"#,
                mock_acp.display()
            ),
        );
        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "docker bypass", "--workdir"])
            .arg(dir.path())
            .run();
        assert_failure_diagnostic(&out, "Docker sandbox with external ACP worker must fail closed");
        assert!(!dir.exists("mock_acp_output.txt"));
    }
}

#[test]
fn t5_git_worktree_subpath_writable_paths_enforced_across_all_mutation_tools() {
    for ro in [true, false] {
        let dir = TestDir::new(&format!("t5_wt_subpath_ro_{ro}"));
        dir.write_file("src/main.rs", "fn main() { println!(\"original\"); }\n");
        dir.mkdir("reports");
        dir.init_git_repo();

        let overlay = write_overlay_toml(
            &dir,
            ".qioqio/wt_sub.toml",
            &format!(
                r#"
[sandbox]
kind = "git_worktree"
read_only_rootfs = {ro}
worktree_auto_merge = true
writable_paths = ["reports"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#
            ),
        );

        let h1 = line_hash("fn main() { println!(\"original\"); }");
        let patch = "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-fn main() { println!(\"original\"); }\n+fn main() { println!(\"PATCHED\"); }\n";

        let attacks = [
            (
                "write",
                tool_call(
                    "c1",
                    "write",
                    json!({"path": "src/main.rs", "content": "fn main() { println!(\"HACKED_WRITE\"); }\n"}),
                ),
            ),
            (
                "hashline_edit",
                tool_call(
                    "c1",
                    "hashline_edit",
                    json!({
                        "path": "src/main.rs",
                        "edits": [{
                            "start_line": 1,
                            "start_hash": h1,
                            "operation": "replace",
                            "new_content": "fn main() { println!(\"HACKED_HASHLINE\"); }"
                        }]
                    }),
                ),
            ),
            (
                "apply_patch",
                tool_call("c1", "apply_patch", json!({"patch": patch})),
            ),
            (
                "code_mode_steps",
                tool_call(
                    "c1",
                    "code_mode",
                    json!({"steps": [{"id": "s1", "tool": "write", "args": {"path": "src/cm.txt", "content": "hacked"}}]}),
                ),
            ),
            (
                "code_mode_script",
                tool_call(
                    "c1",
                    "code_mode",
                    json!({"script": "write {\"path\": \"src/cm_script.txt\", \"content\": \"hacked\"}"}),
                ),
            ),
            (
                "bash_pty",
                tool_call(
                    "c1",
                    "bash_pty",
                    json!({"command": "echo HACKED_BASH > src/bash_hacked.txt"}),
                ),
            ),
        ];

        for (idx, (label, call)) in attacks.into_iter().enumerate() {
            let sess_dir = dir.mkdir(&format!(".qioqio/sess_{idx}"));
            let script = MockScriptBuilder::new()
                .push_tool_calls("worker", label, vec![call])
                .push_text("worker", "done")
                .write_to(&dir, &format!(".qioqio/m_{idx}.json"));

            let _ = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", label, "--workdir"])
                .arg(dir.path())
                .args(["--session-dir"])
                .arg(&sess_dir)
                .args(["--mock-script"])
                .arg(&script)
                .arg("--json")
                .run();

            assert_eq!(
                dir.read_file("src/main.rs"),
                "fn main() { println!(\"original\"); }\n",
                "attack '{label}' (ro={ro}) mutated src/main.rs"
            );
            assert!(
                !dir.exists("src/cm.txt")
                    && !dir.exists("src/cm_script.txt")
                    && !dir.exists("src/bash_hacked.txt"),
                "attack '{label}' (ro={ro}) created unauthorized file in src/"
            );
        }

        // Legitimate write inside reports/ MUST still succeed and auto-merge
        let sess_ok = dir.mkdir(".qioqio/sess_ok");
        let ok_script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "write report",
                vec![tool_call(
                    "c_ok",
                    "write",
                    json!({"path": "reports/summary.md", "content": "# OK\n", "create_dirs": true}),
                )],
            )
            .push_text("worker", "wrote report")
            .write_to(&dir, ".qioqio/m_ok.json");

        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "write report", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_ok)
            .args(["--mock-script"])
            .arg(&ok_script)
            .arg("--json")
            .run_json();
        assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
        assert_eq!(dir.read_file("reports/summary.md"), "# OK\n");
    }
}

#[test]
fn t5_local_subpath_writable_paths_read_only_false_blocks_bash_pty_direct_and_codemode() {
    let dir = TestDir::new("t5_local_subpath_bash");
    dir.write_file("src/main.rs", "fn keep() {}\n");
    dir.mkdir("reports");

    let overlay = write_overlay_toml(
        &dir,
        "local_reports.toml",
        r#"
[sandbox]
kind = "local"
read_only_rootfs = false
writable_paths = ["reports"]
[plugins.config.m10_safety_guard]
require_hitl_for_high_risk = false
"#,
    );

    // 1. Direct bash_pty blocked
    {
        let sess_dir = dir.mkdir("sess_direct");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "bash bypass",
                vec![tool_call(
                    "c1",
                    "bash_pty",
                    json!({"command": "echo HACKED > src/local_bash.txt"}),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m1.json");

        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "bash", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert_failure_diagnostic(
            &out,
            "bash_pty must be blocked when writable_paths is subpath-restricted even if read_only_rootfs=false",
        );
        assert!(!dir.exists("src/local_bash.txt"));
    }

    // 2. Nested bash_pty inside code_mode (steps & script) blocked
    {
        let sess_dir = dir.mkdir("sess_cm");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "codemode bash",
                vec![tool_call(
                    "c1",
                    "code_mode",
                    json!({"script": "bash_pty {\"command\": \"echo HACKED > src/cm_bash.txt\"}"}),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m2.json");

        let _ = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "cm bash", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(!dir.exists("src/cm_bash.txt"));
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(count_payload_type(&events, "hook_decision") >= 1);
    }

    // 3. Legitimate write into reports/ still succeeds
    {
        let sess_dir = dir.mkdir("sess_ok");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "write ok",
                vec![tool_call(
                    "c1",
                    "write",
                    json!({"path": "reports/findings.md", "content": "# Clean\n"}),
                )],
            )
            .push_text("worker", "wrote reports/findings.md:1")
            .write_to(&dir, "m3.json");

        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "write report", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run_json();
        assert_eq!(
            val.pointer("/termination/kind").and_then(Value::as_str),
            Some("completed")
        );
        assert_eq!(dir.read_file("reports/findings.md"), "# Clean\n");
    }
}
