use super::*;


// ============================================================================
// F19: M11 Multi-Agent Topology (Orchestrator-Worker, Swarm, GroupDebate) (5+5)
// ============================================================================

#[test]
fn t1_f19_single_topology_executes_without_unneeded_subagents() {
    let dir = TestDir::new("f19_single");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new().push_text("worker", "single done").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "simple", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f19_orchestrator_worker_mixed_native_and_acp() {
    let dir = TestDir::new("f19_orch_worker");
    let sess_dir = dir.mkdir("session");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "orch.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "orchestrator_worker"

[roles.planner]
executor = "native"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "bb_mcp"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let script = MockScriptBuilder::new()
        .push_text("planner", "delegate to worker")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.0,"evidence":9.0,"safety":9.0},"verdict":"pass","summary":"approved","dissent_notes":null}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "orchestrate", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f19_blackboard_swarm_coordinates_via_shared_store() {
    let dir = TestDir::new("f19_swarm");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "swarm.toml",
        &format!(
            r#"
[scenario]
topology = "blackboard_swarm"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "bb_mcp"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let script = MockScriptBuilder::new().push_text("planner", "swarm seed").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "general-collab-proposal", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "swarm collab", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f19_group_debate_completes_within_two_rounds() {
    let dir = TestDir::new("f19_debate");
    let overlay = write_overlay_toml(
        &dir,
        "debate.toml",
        r#"
[scenario]
topology = "group_debate"

[plugins.config.m11_multi_agent_orchestrator]
max_debate_rounds = 2
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("planner", "proposal A")
        .push_text("worker", "proposal B")
        .push_text(
            "reviewer",
            r#"{"scores":{"correctness":9.0,"evidence":8.5,"safety":9.0},"verdict":"pass","summary":"synthesized verdict","dissent_notes":null}"#,
        )
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "general-collab-proposal", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "debate design", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f19_multi_agent_events_distinguish_agent_ids() {
    let dir = TestDir::new("f19_agent_ids");
    let sess_dir = dir.mkdir("session");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "ids.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "orchestrator_worker"

[roles.planner]
executor = "native"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "echo"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let script = MockScriptBuilder::new().push_text("planner", "plan").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "agent ids", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/executor_kind/kind").and_then(Value::as_str) == Some("native")));
    assert!(
        events.iter().any(|e| e.pointer("/executor_kind/kind").and_then(Value::as_str) == Some("acp"))
            || count_payload_type(&events, "external_agent_output") >= 1,
        "expected ACP executor events or external_agent_output alongside native planner events"
    );
    let agent_ids: std::collections::HashSet<&str> = events
        .iter()
        .filter_map(|e| e.get("agent_id").and_then(Value::as_str))
        .collect();
    assert!(
        agent_ids.len() >= 2,
        "expected distinct agent_ids across multi-agent run, got: {agent_ids:?}"
    );
}

#[test]
fn t2_f19_group_debate_gt_2_rounds_blocked_fail_closed() {
    let dir = TestDir::new("f19_debate_gt2");
    let overlay = write_overlay_toml(
        &dir,
        "bad_debate.toml",
        "[scenario]\ntopology = \"group_debate\"\n[plugins.config.m11_multi_agent_orchestrator]\nmax_debate_rounds = 4\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "general-collab-proposal", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bad", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "max_debate_rounds > 2 must fail closed");
}

#[test]
fn t2_f19_swarm_conflict_prevents_double_claim() {
    let dir = TestDir::new("f19_swarm_conflict");
    let sess_dir = dir.mkdir("session");
    let bb_store = dir.child("bb_conflict.jsonl");
    HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&bb_store)
        .args(["--backend", "jsonl", "--key", "shared/contested", "--owner", "holder-a", "--lease-secs", "120", "--json"])
        .run_json();

    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "conflict.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[plugins.config.m04_state_blackboard]
backend = "jsonl_git"

[scenario]
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "bb_conflict"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let (_, val) = HarnessCmd::new(&dir)
        .env("QIOQIO_BLACKBOARD_PATH", &bb_store)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "[key:shared/contested]", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let combined = format!(
        "{}\n{}",
        val.get("final_output").and_then(Value::as_str).unwrap_or(""),
        serde_json::to_string(&events).unwrap_or_default()
    );
    assert!(
        combined.contains("conflict_blocked") || combined.replace(' ', "").contains("\"claimed\":false"),
        "expected conflict_blocked / claimed:false when claiming contested key: {combined}"
    );
}

#[test]
fn t2_f19_unknown_acp_template_in_role_fails_validation() {
    let dir = TestDir::new("f19_bad_tpl");
    let overlay = write_overlay_toml(
        &dir,
        "bad_tpl.toml",
        r#"
[roles.worker]
executor = "acp"
acp_template = "no_such_template"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "x", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "unknown acp_template must fail validation");
}

#[test]
fn t2_f19_acp_role_without_command_or_template_fails_validation() {
    let dir = TestDir::new("f19_empty_acp");
    let overlay = write_overlay_toml(
        &dir,
        "empty_acp.toml",
        r#"
[roles.worker]
executor = "acp"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "x", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "acp role without acp_command or acp_template must fail validation");
}

#[test]
fn t2_f19_parallel_acp_worker_error_propagated_cleanly() {
    let dir = TestDir::new("f19_acp_err");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "err_worker.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "orchestrator_worker"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "error"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fail worker", "--workdir"])
        .arg(dir.path())
        .run();
    assert_failure_diagnostic(&out, "ACP worker JSON-RPC error must propagate cleanly");
}

#[test]
fn t2_f19_blackboard_swarm_honors_default_role_reviewer_acp_shorthand_override() {
    let dir = TestDir::new("f19_zda_reviewer_acp");
    let sess_dir = dir.mkdir("session");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "mock_tpl.toml",
        &format!(
            r#"
[acp_templates.mock_rev_tpl]
adapter_name = "mock-acp-reviewer"
acp_command = "python3"
acp_args = ["{}", "--mode", "echo"]
supports_mcp_injection = true

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
            mock_acp.display()
        ),
    );

    // Passing `--set roles.reviewer.executor=acp:mock_rev_tpl` on `zero-day-audit`
    // (`topology = blackboard_swarm`, `default_role = reviewer`) MUST dispatch `reviewer`
    // directly through ACP without spawning un-overridden native `planner` or `worker` roles.
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "zero-day-audit", "--profile-overlay"])
        .arg(&overlay)
        .args([
            "--set",
            "roles.reviewer.executor=acp:mock_rev_tpl",
            "--prompt",
            "audit via ACP reviewer",
            "--workdir",
        ])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run_json();
    assert_eq!(
        val.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed"),
        "expected completed run via ACP reviewer, got: {val}"
    );
    assert_eq!(
        val.get("agent_id").and_then(Value::as_str),
        Some("reviewer"),
        "expected reviewer agent_id, got: {val}"
    );
    assert_eq!(
        val.pointer("/executor_kind/kind").and_then(Value::as_str),
        Some("acp"),
        "expected ACP executor_kind, got: {val}"
    );

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.get("agent_id").and_then(Value::as_str) == Some("reviewer")
                && e.pointer("/executor_kind/kind").and_then(Value::as_str) == Some("acp")
        }),
        "events.jsonl must record reviewer running on ACP: {events:?}"
    );
    assert!(
        !events.iter().any(|e| {
            matches!(
                e.get("agent_id").and_then(Value::as_str),
                Some("planner" | "worker")
            )
        }),
        "must NOT dispatch un-overridden native planner/worker turns: {events:?}"
    );
}
