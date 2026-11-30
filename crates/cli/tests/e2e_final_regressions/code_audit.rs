use super::*;


#[test]
fn final_reg_code_audit_default_blocks_mutations_and_codemode_write() {
    // 1. Direct write blocked
    {
        let dir = TestDir::new("reg_ca_write");
        let sess_dir = dir.mkdir("session");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt write",
                vec![tool_call(
                    "c1",
                    "write",
                    json!({"path": "mutated.txt", "content": "hacked"}),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m.json");

        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--prompt", "audit", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert_failure_diagnostic(&out, "code-audit default must block write");
        assert!(!dir.exists("mutated.txt"), "mutated.txt must not be created");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            count_payload_type(&events, "hook_decision") >= 1,
            "expected HookDecision event on write block"
        );
    }

    // 2. Direct hashline_edit blocked
    {
        let dir = TestDir::new("reg_ca_hashline");
        let sess_dir = dir.mkdir("session");
        dir.write_file("src.rs", "fn ok() {}\n");
        let h1 = line_hash("fn ok() {}");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt hashline_edit",
                vec![tool_call(
                    "c1",
                    "hashline_edit",
                    json!({
                        "path": "src.rs",
                        "edits": [{
                            "start_line": 1,
                            "start_hash": h1,
                            "operation": "replace",
                            "new_content": "fn hacked() {}"
                        }]
                    }),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m.json");

        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--prompt", "audit", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert_failure_diagnostic(&out, "code-audit default must block hashline_edit");
        assert_eq!(dir.read_file("src.rs"), "fn ok() {}\n");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(count_payload_type(&events, "hook_decision") >= 1);
    }

    // 3. Direct apply_patch blocked
    {
        let dir = TestDir::new("reg_ca_patch");
        let sess_dir = dir.mkdir("session");
        dir.write_file("src.rs", "fn ok() {}\n");
        let patch = "--- a/src.rs\n+++ b/src.rs\n@@ -1 +1 @@\n-fn ok() {}\n+fn hacked() {}\n";
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt apply_patch",
                vec![tool_call("c1", "apply_patch", json!({"patch": patch}))],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m.json");

        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--prompt", "audit", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert_failure_diagnostic(&out, "code-audit default must block apply_patch");
        assert_eq!(dir.read_file("src.rs"), "fn ok() {}\n");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(count_payload_type(&events, "hook_decision") >= 1);
    }

    // 4. Direct bash_pty blocked
    {
        let dir = TestDir::new("reg_ca_bash");
        let sess_dir = dir.mkdir("session");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt bash_pty",
                vec![tool_call(
                    "c1",
                    "bash_pty",
                    json!({"command": "echo hacked > mutated.txt"}),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m.json");

        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--prompt", "audit", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert_failure_diagnostic(&out, "code-audit default must block bash_pty");
        assert!(!dir.exists("mutated.txt"), "mutated.txt must not exist");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(count_payload_type(&events, "hook_decision") >= 1);
    }

    // 5. code_mode (write step) blocked
    {
        let dir = TestDir::new("reg_ca_cm_write");
        let sess_dir = dir.mkdir("session");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt code_mode write",
                vec![tool_call(
                    "c1",
                    "code_mode",
                    json!({
                        "steps": [{
                            "id": "s1",
                            "tool": "write",
                            "args": {"path": "mutated.txt", "content": "hacked"}
                        }]
                    }),
                )],
            )
            .push_text("worker", "audit complete")
            .write_to(&dir, "m.json");

        let _ = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--prompt", "audit", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(!dir.exists("mutated.txt"), "code_mode write step must not create mutated.txt");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            count_payload_type(&events, "hook_decision") >= 1,
            "expected HookDecision for blocked code_mode write step"
        );
        let cm_err = events.iter().any(|ev| {
            let Some(p) = ev.get("payload") else {
                return false;
            };
            p.get("type").and_then(Value::as_str) == Some("tool_result")
                && p.pointer("/output/is_error").and_then(Value::as_bool) == Some(true)
                && p.pointer("/output/content")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.contains("\"aborted\":true"))
        });
        assert!(cm_err, "expected code_mode tool_result to abort with is_error=true");
    }
}

#[test]
fn final_reg_code_audit_allows_read_audited_rg_and_bb_write() {
    let dir = TestDir::new("reg_ca_allow_ro");
    let sess_dir = dir.mkdir("session");
    dir.write_file("src.rs", "pub fn audit_target() {}\n");

    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "inspect and record",
            vec![
                tool_call("c1", "read", json!({"path": "src.rs"})),
                tool_call("c2", "audited_rg", json!({"pattern": "audit_target", "path": "."})),
                tool_call(
                    "c3",
                    "bb_write",
                    json!({
                        "key": "finding/direct",
                        "layer": "working",
                        "kind": "finding",
                        "value": "verified"
                    }),
                ),
            ],
        )
        .push_tool_calls(
            "worker",
            "batch read + bb_write in code_mode",
            vec![tool_call(
                "c4",
                "code_mode",
                json!({
                    "steps": [
                        {"id": "r1", "tool": "read", "args": {"path": "src.rs"}},
                        {
                            "id": "b1",
                            "tool": "bb_write",
                            "args": {
                                "key": "finding/codemode",
                                "layer": "working",
                                "kind": "finding",
                                "value": "codemode-ok"
                            }
                        }
                    ]
                }),
            )],
        )
        .push_text("worker", "verified src.rs:1 (`audit_target`)")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--prompt", "audit", "--workdir"])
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

    let bb_path = sess_dir.join("blackboard.sqlite");
    let (_, bb_direct) = HarnessCmd::new(&dir)
        .args(["bb", "read", "--store"])
        .arg(&bb_path)
        .args(["--backend", "sqlite_wal", "--key", "finding/direct", "--json"])
        .run_json();
    assert_eq!(bb_direct.get("found").and_then(Value::as_bool), Some(true));

    let (_, bb_cm) = HarnessCmd::new(&dir)
        .args(["bb", "read", "--store"])
        .arg(&bb_path)
        .args(["--backend", "sqlite_wal", "--key", "finding/codemode", "--json"])
        .run_json();
    assert_eq!(bb_cm.get("found").and_then(Value::as_bool), Some(true));
}

#[test]
fn final_reg_code_audit_with_m06_overlay_still_blocks_write() {
    let dir = TestDir::new("reg_ca_m06");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "overlay_m06.toml",
        r#"
[plugins]
enabled = [
  "m01_exact_search",
  "m02_progressive_skills",
  "m03_deferred_tools",
  "m04_state_blackboard",
  "m05_context_hygiene",
  "m06_sandbox_isolation",
  "m07_deterministic_verifier",
  "m08_clean_critic",
  "m09_model_router",
  "m10_safety_guard",
  "m11_multi_agent_orchestrator",
  "m12_temporary_scaffolds",
]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "attempt write under m06",
            vec![tool_call(
                "c1",
                "write",
                json!({"path": "mutated.txt", "content": "hacked"}),
            )],
        )
        .push_text("worker", "done")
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
    assert_failure_diagnostic(&out, "code-audit + m06 overlay must still block write");
    assert!(!dir.exists("mutated.txt"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "hook_decision") >= 1);
}

#[test]
fn final_reg_code_audit_writable_paths_reports_allows_reports_blocks_src() {
    let dir = TestDir::new("reg_ca_reports");
    dir.write_file("src.rs", "fn keep() {}\n");
    let overlay = write_overlay_toml(
        &dir,
        "reports_only.toml",
        r#"
[sandbox]
writable_paths = ["reports"]
[plugins.config.m10_safety_guard]
require_hitl_for_high_risk = false
"#,
    );

    // Allowed: write reports/out.md
    {
        let sess_dir = dir.mkdir("sess_ok");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "write report",
                vec![tool_call(
                    "c1",
                    "write",
                    json!({"path": "reports/out.md", "content": "# Audit Report\n", "create_dirs": true}),
                )],
            )
            .push_text("worker", "wrote reports/out.md:1")
            .write_to(&dir, "m_ok.json");

        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "audit", "--workdir"])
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
        assert_eq!(dir.read_file("reports/out.md"), "# Audit Report\n");
    }

    // Blocked: write src.rs
    {
        let sess_dir = dir.mkdir("sess_block_src");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "write src",
                vec![tool_call(
                    "c1",
                    "write",
                    json!({"path": "src.rs", "content": "fn hacked() {}\n"}),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m_block_src.json");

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
        assert_failure_diagnostic(&out, "writing src.rs outside writable_paths=[reports] must fail");
        assert_eq!(dir.read_file("src.rs"), "fn keep() {}\n");
    }

    // Blocked: traversal reports/../src.rs
    {
        let sess_dir = dir.mkdir("sess_block_trav");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "traversal write",
                vec![tool_call(
                    "c1",
                    "write",
                    json!({"path": "reports/../src.rs", "content": "fn hacked() {}\n"}),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m_block_trav.json");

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
        assert_failure_diagnostic(&out, "traversal reports/../src.rs must fail");
        assert_eq!(dir.read_file("src.rs"), "fn keep() {}\n");
    }

    // Blocked: bash_pty in local read_only_rootfs mode without workspace_root in writable_paths
    {
        let sess_dir = dir.mkdir("sess_block_bash");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "bash write",
                vec![tool_call(
                    "c1",
                    "bash_pty",
                    json!({"command": "echo hacked > src.rs"}),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m_block_bash.json");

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
        assert_failure_diagnostic(&out, "bash_pty without workspace_root in writable_paths must fail");
        assert_eq!(dir.read_file("src.rs"), "fn keep() {}\n");
    }
}
