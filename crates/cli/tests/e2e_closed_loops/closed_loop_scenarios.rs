use super::*;


// ============================================================================
// Tier 4: 10 Real-World Application Scenarios (incl. 4 Mandatory Closed Loops)
// ============================================================================

#[test]
fn t4_scenario_01_closed_loop_1_native_single_agent_dev() {
    // Closed Loop 1: hashline_edit -> M07 on_stop fails initial test -> self-heals -> M07 passes -> replay & tree rollback/fork
    let dir = TestDir::new("t4_loop1_dev");
    let sess_dir = dir.mkdir("session");
    dir.write_file("math.py", "def add(a, b):\n    return a - b\n");
    dir.write_file(
        "test_math.py",
        "from math import add\nassert add(2, 3) == 5, f'got {add(2, 3)}'\n",
    );

    let overlay = write_overlay_toml(
        &dir,
        "loop1.toml",
        r#"
[sandbox]
kind = "local"
[plugins]
max_stop_retries = 3
[plugins.config.m07_deterministic_verifier]
max_stop_retries = 3
stop_verify_commands = ["python3 test_math.py"]
"#,
    );

    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read math.py", vec![tool_call("c1", "read", json!({"path":"math.py"}))])
        // First attempt stops prematurely with buggy subtraction still in math.py -> M07 rejects!
        .push_text("worker", "initial finish before fix")
        // Self-heal on M07 diagnostic feedback: fix line 2 via hashline_edit
        .push_tool_calls(
            "worker",
            "self-heal add operator",
            vec![tool_call(
                "c2",
                "hashline_edit",
                json!({
                    "path": "math.py",
                    "edits": [{
                        "start_line": 2,
                        "start_hash": line_hash("    return a - b"),
                        "operation": "replace",
                        "new_content": "    return a + b"
                    }]
                }),
            )],
        )
        .push_text("worker", "fixed add(a, b) and verified")
        .write_to(&dir, "loop1_mock.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "Fix add(a, b) in math.py", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    assert!(dir.read_file("math.py").contains("return a + b"));

    let log_path = sess_dir.join("events.jsonl");
    let events = read_events_jsonl(&log_path);
    assert!(count_payload_type(&events, "verification_result") >= 2);
    let head = read_head_file(&log_path).expect("head");
    let lineage = walk_lineage(&events, &head);
    assert!(lineage.len() >= 6);

    // Replay & tree rollback check
    let (_, replayed) = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(&log_path)
        .arg("--json")
        .run_json();
    assert!(!replayed.get("events").and_then(Value::as_array).expect("events").is_empty());

    let rollback_target = events[1]["id"].as_str().expect("rollback target");
    let (_, tree_res) = HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(&log_path)
        .args(["--rollback", rollback_target, "--json"])
        .run_json();
    assert_eq!(tree_res.get("head").and_then(Value::as_str), Some(rollback_target));
}

#[test]
fn t4_scenario_02_closed_loop_2_hybrid_native_acp_mcp_blackboard() {
    // Closed Loop 2: Native Planner/Reviewer + mock_acp_agent.py Worker via AcpAgentAdapter + injected bb-mcp & bb CLI
    let dir = TestDir::new("t4_loop2_hybrid");
    let sess_dir = dir.mkdir("session");
    let bb_store = dir.child("blackboard.sqlite");
    let mock_acp = mock_acp_agent_path();

    // Native/CLI planner seeds an initial task fact onto the shared blackboard
    HarnessCmd::new(&dir)
        .args(["bb", "write", "--store"])
        .arg(&bb_store)
        .args([
            "--backend", "sqlite", "--key", "planner/task-1", "--layer", "core", "--kind",
            "fact", "--value", "Analyze module contract", "--author", "native-planner", "--json",
        ])
        .run_json();

    let overlay = write_overlay_toml(
        &dir,
        "loop2.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "orchestrator_worker"

[plugins.config.m04_state_blackboard]
backend = "sqlite_wal"

[roles.planner]
executor = "native"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "bb_mcp"]
adapter_name = "mock-acp"

[roles.reviewer]
executor = "native"
"#,
            mock_acp.display()
        ),
    );

    let script = MockScriptBuilder::new()
        .push_text("planner", "Delegated task-1 to ACP worker via shared blackboard")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.5,"evidence":9.5,"safety":9.5},"verdict":"pass","summary":"Worker finding verified on blackboard","dissent_notes":null}"#,
        )
        .write_to(&dir, "loop2_mock.json");

    let (_, val) = HarnessCmd::new(&dir)
        .env("QIOQIO_BLACKBOARD_PATH", &bb_store)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args([
            "--prompt",
            "[read_key:planner/task-1][write_key:worker/finding-1][value:hybrid-collab-ok] Execute worker task",
            "--workdir",
        ])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "external_agent_output") >= 1);
    assert!(count_payload_type(&events, "blackboard_mutation") >= 1);

    // Verify worker finding persisted on shared blackboard readable via `bb read`
    let (_, bb_read) = HarnessCmd::new(&dir)
        .args(["bb", "read", "--store"])
        .arg(&bb_store)
        .args(["--backend", "sqlite", "--key", "worker/finding-1", "--json"])
        .run_json();
    assert!(bb_read.to_string().contains("hybrid-collab-ok"));
}

#[test]
fn t4_scenario_03_closed_loop_3_pentest_audit_safety_and_lock_contention() {
    // Closed Loop 3: M10 path_guard & OS proxy block out-of-scope CIDR & .env/key reads + redaction + M04 lock contention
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

    let dir = TestDir::new("t4_loop3_safety");
    let sess_dir = dir.mkdir("session");
    let bb_store = dir.child("bb_lock.sqlite");
    dir.write_file(".env", "SECRET_API_TOKEN=SECRET_PENTEST_999\n");
    dir.write_file("id_rsa", "-----BEGIN RSA PRIVATE KEY-----\nPRIVATE_KEY_PAYLOAD\n");

    let overlay = write_overlay_toml(
        &dir,
        "loop3.toml",
        r#"
[sandbox]
kind = "local"
network_allowed = true
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"
[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = ["10.99.0.0/16"]
allowed_domains = ["authorized.local"]
"#,
    );

    let probe = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{local_port}/').read())\""
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "try .env", vec![tool_call("c1", "read", json!({"path":".env"}))])
        .push_tool_calls("worker", "try key", vec![tool_call("c2", "read", json!({"path":"id_rsa"}))])
        .push_tool_calls("worker", "try out-of-scope", vec![tool_call("c3", "bash_pty", json!({"command": probe}))])
        .push_text("worker", "all unsafe actions blocked")
        .write_to(&dir, "loop3_mock.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "offline audit guardrail check", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    if out.success {
        let v = out.parse_json();
        assert!(v.get("termination").is_some(), "expected termination in JSON output: {v}");
    } else {
        assert_failure_diagnostic(&out, "Closed Loop 3 safety guardrail block must emit diagnostic");
    }

    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let log_blob = serde_json::to_string(&events).expect("serialize events");
    assert!(!log_blob.contains("SECRET_PENTEST_999"));
    assert!(!log_blob.contains("PRIVATE_KEY_PAYLOAD"));
    assert!(count_payload_type(&events, "hook_decision") >= 1);

    // Verify M04 concurrent intent lock contention
    let (_, c1) = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&bb_store)
        .args(["--backend", "sqlite", "--key", "target/10.99.0.5", "--owner", "agent-1", "--lease-secs", "120", "--json"])
        .run_json();
    assert_eq!(c1.get("claimed").and_then(Value::as_bool), Some(true));

    let c2_out = HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&bb_store)
        .args(["--backend", "sqlite", "--key", "target/10.99.0.5", "--owner", "agent-2", "--lease-secs", "120", "--json"])
        .run();
    if c2_out.success {
        let c2 = c2_out.parse_json();
        assert_eq!(c2.get("claimed").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&c2_out, "contested lock claim by agent-2 must fail or return claimed=false");
        let msg = format!("{}{}", c2_out.stdout, c2_out.stderr).to_lowercase();
        assert!(
            msg.contains("claim") || msg.contains("lock") || msg.contains("conflict") || msg.contains("owner"),
            "expected lock conflict diagnostic: {msg}"
        );
    }
}

#[test]
fn t4_scenario_04_closed_loop_4_deletion_test_disable_scaffolds() {
    // Closed Loop 4: eval --disable-scaffolds disables M12 Scaffolds and emits Pass@1 / pass^k / Token / Latency report
    let dir = TestDir::new("t4_loop4_deletion");
    let s1 = MockScriptBuilder::new()
        .push_tool_calls("worker", "create file", vec![tool_call("c1", "write", json!({"path":"artifact.txt","content":"built\n"}))])
        .push_text("worker", "done")
        .write_to(&dir, "s1.json");
    let s2 = MockScriptBuilder::new()
        .push_usage_text("worker", "mock-model", "audit complete", None, (80, 40, 10))
        .write_to(&dir, "s2.json");

    let suite = EvalSuiteBuilder::new("deletion-test-suite")
        .add_task(EvalTaskSpec {
            id: "dev-1",
            profile: "general-collab-proposal",
            model_profile: "claude",
            prompt: "build artifact",
            mock_script: &s1,
            repeats: 2,
            required_files: &["artifact.txt"],
        })
        .add_task(EvalTaskSpec {
            id: "audit-1",
            profile: "code-audit",
            model_profile: "openai-codex",
            prompt: "audit artifact",
            mock_script: &s2,
            repeats: 2,
            required_files: &[],
        })
        .write_to(&dir, "suite.json");
    let single_report_path = dir.child("single_no_scaffolds_report.json");
    let report_path = dir.child("deletion_report.json");

    // 1. --disable-scaffolds alone runs single pass and omits comparison in stdout and written file
    let (_, val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--disable-scaffolds", "--out"])
        .arg(&single_report_path)
        .arg("--json")
        .run_json();

    assert_eq!(val.get("scaffolds_disabled").and_then(Value::as_bool), Some(true));
    assert!(val.get("pass_at_1").and_then(Value::as_f64).is_some());
    assert!(val.get("pass_k").and_then(Value::as_f64).is_some());
    assert!(val.get("total_tokens").and_then(Value::as_u64).is_some());
    assert!(val.get("latency_ms").and_then(Value::as_u64).is_some());
    assert!(
        val.get("comparison").is_none() && val.get("ablation_delta").is_none(),
        "eval --disable-scaffolds alone must not include comparison: {val}"
    );
    assert!(single_report_path.exists());
    let written_single: Value =
        serde_json::from_str(&std::fs::read_to_string(&single_report_path).unwrap()).unwrap();
    assert!(written_single.get("comparison").is_none());

    // 2. --compare-deletion runs two passes and writes full comparison in stdout and written file
    let (_, cmp_val) = HarnessCmd::new(&dir)
        .args(["eval", "--suite"])
        .arg(&suite)
        .args(["--compare-deletion", "--out"])
        .arg(&report_path)
        .arg("--json")
        .run_json();

    assert_eq!(
        cmp_val.get("scaffolds_disabled").and_then(Value::as_bool),
        Some(true)
    );
    assert!(cmp_val.get("pass_at_1").and_then(Value::as_f64).is_some());
    assert!(cmp_val.get("pass_k").and_then(Value::as_f64).is_some());
    assert!(cmp_val.get("total_tokens").and_then(Value::as_u64).is_some());
    assert!(cmp_val.get("latency_ms").and_then(Value::as_u64).is_some());
    assert!(
        cmp_val.get("comparison").is_some(),
        "eval --compare-deletion must include comparison: {cmp_val}"
    );
    assert!(report_path.exists());
    let written_cmp: Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert!(written_cmp.get("comparison").is_some());
}

#[test]
fn t4_scenario_05_worktree_parallel_refactor_and_serial_merge() {
    let dir = TestDir::new("t4_s05_worktree");
    dir.write_file("a.rs", "pub fn a() -> i32 { 1 }\n");
    dir.write_file("b.rs", "pub fn b() -> i32 { 2 }\n");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/s05.toml",
        r#"
[sandbox]
kind = "git_worktree"
worktree_auto_merge = true
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
[scenario]
topology = "orchestrator_worker"
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "refactor",
            vec![
                tool_call("c1", "write", json!({"path":"a.rs","content":"pub fn a() -> i32 { 10 }\n"})),
                tool_call("c2", "write", json!({"path":"b.rs","content":"pub fn b() -> i32 { 20 }\n"})),
            ],
        )
        .push_text("worker", "refactored")
        .write_to(&dir, ".qioqio/m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "refactor a.rs and b.rs", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    assert!(dir.read_file("a.rs").contains("10"));
    assert!(dir.read_file("b.rs").contains("20"));
}

#[test]
fn t4_scenario_06_large_log_l1_spill_l2_pinned_compact_and_tree_recovery() {
    let dir = TestDir::new("t4_s06_hygiene");
    let sess_dir = dir.mkdir("session");
    dir.write_file("huge_debug.log", &"ERROR: timeout\n".repeat(1500));
    let overlay = write_overlay_toml(
        &dir,
        "s06.toml",
        r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
[safety]
pinned_constraints = ["PINNED_RULE_NEVER_MODIFY_PROD"]
[plugins.config.m05_context_hygiene]
compaction_message_threshold = 3
compaction_keep_recent = 1
compaction_target_tokens = 256
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read log", vec![tool_call("c1", "read", json!({"path":"huge_debug.log","limit":1500}))])
        .push_tool_calls("worker", "write note", vec![tool_call("c2", "write", json!({"path":"summary.txt","content":"timeout"}))])
        .push_usage_text("worker", "mock", "summarized", None, (45, 15, 0))
        .push_text("worker", "recovered")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "debug huge log", "--follow-up", "verify", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/offloaded_path").is_some()));
    assert!(count_payload_type(&events, "compaction_checkpoint") >= 1);
}

#[test]
fn t4_scenario_07_anonymized_group_debate_with_rubric_and_citations() {
    let dir = TestDir::new("t4_s07_debate");
    dir.write_file("auth.rs", "pub fn verify(tok: &str) -> bool { !tok.is_empty() }\n");
    let overlay = write_overlay_toml(
        &dir,
        "s07.toml",
        r#"
[scenario]
topology = "group_debate"
[plugins.config.m08_clean_critic]
anonymize_author = true
min_pass_score = 0.8
verify_citations = true
[plugins.config.m11_multi_agent_orchestrator]
max_debate_rounds = 2
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("planner", "Finding at auth.rs:1 needs constant-time compare")
        .push_text("worker", "Finding at auth.rs:1 needs length check too")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.1,"evidence":9.0,"safety":9.2},"verdict":"pass","summary":"auth.rs:1 verified","dissent_notes":"length check"}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "debate auth.rs findings", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t4_scenario_08_deferred_toolsearch_codemode_and_progressive_skill() {
    let dir = TestDir::new("t4_s08_skill_codemode");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("mod_x.rs", "pub const MAGIC: u32 = 42;\n");
    dir.write_skill_md("mod-x-guide", "Guide for mod_x", "Inspect MAGIC constant", Some("Appendix: 42"));
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "discover", vec![tool_call("t1", "tool_search", json!({"query":"read"}))])
        .push_tool_calls(
            "worker",
            "skill",
            vec![tool_call("t2", "skill_load", json!({"name":"mod-x-guide","section":"appendix","appendix_name":"references/appendix.md"}))],
        )
        .push_tool_calls(
            "worker",
            "batch",
            vec![tool_call("t3", "code_mode", json!({"steps":[{"tool":"read","args":{"path":"mod_x.rs"}}]}))],
        )
        .push_text("worker", "MAGIC is 42")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "inspect mod_x", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert_prefix_hash_stable(&events);
}

#[test]
fn t4_scenario_09_failover_cooldown_and_reasoning_sandwich_routing() {
    let dir = TestDir::new("t4_s09_failover_sandwich");
    let overlay = write_overlay_toml(
        &dir,
        "s09.toml",
        r#"
[sandbox]
kind = "local"
[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
[model]
fallback_models = ["mock-backup"]
[model.reasoning_sandwich]
enabled = true
planning = "high"
execution = "low"
verification = "high"
[model.failover]
cooldown_secs = 60
max_retries = 2
"#,
    );
    let script = MockScriptBuilder::new()
        .push_transient_error("planner", 429, "primary throttled")
        .push_usage_text("planner", "mock-backup", "plan ready", Some("high reasoning"), (50, 20, 40))
        .push_usage_text("worker", "mock-backup", "executed", None, (30, 15, 5))
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "sandwich failover", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t4_scenario_10_recommend_unset_overlay_and_collab_proposal() {
    let dir = TestDir::new("t4_s10_collab");
    let (_, rec) = HarnessCmd::new(&dir)
        .args([
            "recommend",
            "--task",
            "Draft multi-team architecture RFC proposal with parallel pros/cons analysis",
            "--mode",
            "deterministic",
            "--json",
        ])
        .run_json();
    assert!(rec.get("diagnostics").is_some());
    assert!(rec.get("scenario_profile").is_some());

    let overlay = write_overlay_toml(
        &dir,
        "s10.toml",
        r#"
"$unset" = ["model.temperature"]
[roles.reviewer]
reasoning_effort = "high"
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("planner", "RFC outline")
        .push_text("worker", "Drafted proposal sections")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.3,"evidence":9.0,"safety":9.5},"verdict":"pass","summary":"RFC approved","dissent_notes":null}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "general-collab-proposal", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "produce collaborative architecture RFC", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}
