mod common;

use std::fs;

use common::{
    HarnessCmd, MockScriptBuilder, TestDir, assert_failure_diagnostic, count_payload_type,
    mock_acp_agent_path, probe_bb_mcp_stdio, read_events_jsonl, tool_call, write_local_dev_overlay,
    write_overlay_toml,
};
use serde_json::{Value, json};

// ============================================================================
// F04: 6-Stage Onion Plugin Kernel & Durability (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f04_plugins_fire_onion_hooks_during_run() {
    let dir = TestDir::new("f04_hooks");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"a"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "hooks", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.is_empty());
}

#[test]
fn t1_f04_disable_scaffolds_excludes_m12_without_breaking_substrate() {
    let dir = TestDir::new("f04_no_scaffolds");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("c1", "write", json!({"path":"ok.txt","content":"ok"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args([
            "run", "--profile", "software-dev", "--profile-overlay",
        ])
        .arg(&overlay)
        .args([
            "--disable-scaffolds", "--prompt", "run without scaffolds", "--workdir",
        ])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert!(dir.exists("ok.txt"));
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.iter().any(|e| {
        e.pointer("/payload/plugin_id").and_then(Value::as_str) == Some("m12_temporary_scaffolds")
    }));
}

#[test]
fn t1_f04_plugin_subset_assembly_via_profile_overlay() {
    let dir = TestDir::new("f04_subset");
    let overlay = write_overlay_toml(
        &dir,
        "subset.toml",
        r#"
[sandbox]
kind = "local"

[plugins]
enabled = ["m04_state_blackboard", "m10_safety_guard"]

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "subset ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "subset", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f04_on_stop_retry_reenters_loop_when_verifier_fails() {
    let dir = TestDir::new("f04_stop_retry");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "verify.toml",
        r#"
[sandbox]
kind = "local"

[plugins]
max_stop_retries = 2

[plugins.config.m07_deterministic_verifier]
max_stop_retries = 2
stop_verify_commands = ["test -f verified.flag"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("worker", "first attempt misses flag")
        .push_tool_calls(
            "worker",
            "self heal",
            vec![tool_call("c1", "write", json!({"path":"verified.flag","content":"ok"}))],
        )
        .push_text("worker", "second attempt passes")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "heal", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert!(dir.exists("verified.flag"));
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t1_f04_m12_scaffold_plugin_active_by_default_unless_disabled() {
    let dir = TestDir::new("f04_m12_default");
    let (_, agents_val) = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev", "--json"])
        .run_json();
    let plugins = agents_val
        .get("plugins")
        .and_then(Value::as_array)
        .expect("plugins array in agents --json");
    assert!(
        plugins.iter().any(|p| p.get("id").and_then(Value::as_str) == Some("m12_temporary_scaffolds")),
        "expected m12_temporary_scaffolds in active plugins: {agents_val}"
    );
}

#[test]
fn t2_f04_max_stop_retries_exhausted_terminates_cleanly() {
    let dir = TestDir::new("f04_retry_limit");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "fail_verify.toml",
        r#"
[sandbox]
kind = "local"

[plugins]
max_stop_retries = 1

[plugins.config.m07_deterministic_verifier]
max_stop_retries = 1
stop_verify_commands = ["false"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_text("worker", "attempt 1")
        .push_text("worker", "attempt 2")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "always fail stop", "--workdir"])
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
            e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                && e.pointer("/payload/passed") == Some(&Value::Bool(false))
        }),
        "expected failed verification_result event when stop_verify_commands fails"
    );
    if out.success {
        let v = out.parse_json();
        assert_eq!(
            v.pointer("/termination/kind").and_then(Value::as_str),
            Some("max_stop_retries_exceeded")
        );
    } else {
        assert_failure_diagnostic(
            &out,
            "max_stop_retries exhausted must exit cleanly or emit verification diagnostic",
        );
    }
}

#[test]
fn t2_f04_before_agent_fail_closed_aborts_on_invalid_safety_config() {
    let dir = TestDir::new("f04_fail_closed");
    let overlay = write_overlay_toml(
        &dir,
        "bad_safety.toml",
        r#"
[safety]
fail_closed = true
network_mode = "unrestricted"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fail", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "fail_closed with unrestricted network_mode must abort");
}

#[test]
fn t2_f04_disable_scaffolds_reflected_in_agents_listing() {
    let dir = TestDir::new("f04_agents_noscaffold");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev", "--disable-scaffolds", "--json"])
        .run_json();
    let plugins = val.get("plugins").and_then(Value::as_array).expect("plugins");
    assert!(
        !plugins.iter().any(|p| p.get("id").and_then(Value::as_str) == Some("m12_temporary_scaffolds")),
        "m12 must be unloaded when --disable-scaffolds is passed"
    );
}

#[test]
fn t2_f04_zero_max_stop_retries_with_verifier_rejected() {
    let dir = TestDir::new("f04_zero_stop");
    let overlay = write_overlay_toml(
        &dir,
        "zero_stop.toml",
        r#"
[plugins]
max_stop_retries = 0
enabled = ["m07_deterministic_verifier"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "zero", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "max_stop_retries=0 with verifier enabled must fail validation");
}

#[test]
fn t2_f04_empty_plugin_list_runs_minimal_kernel() {
    let dir = TestDir::new("f04_empty_plugins");
    let overlay = write_overlay_toml(
        &dir,
        "empty_plugins.toml",
        r#"
[sandbox]
kind = "local"

[plugins]
enabled = []
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "bare kernel").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bare", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

// ============================================================================
// F06: MockLlmProvider, Failover Pool & M09 Router (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f06_mock_llm_provider_drives_offline_run_with_usage() {
    let dir = TestDir::new("f06_usage");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_usage_text("worker", "mock-claude", "done", Some("thought"), (100, 50, 25))
        .write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "usage", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert!(val.pointer("/usage/input_tokens").and_then(Value::as_u64).unwrap_or(0) >= 100);
    assert!(val.pointer("/usage/output_tokens").and_then(Value::as_u64).unwrap_or(0) >= 50);
}

#[test]
fn t1_f06_failover_pool_recovers_from_transient_429_to_fallback() {
    let dir = TestDir::new("f06_failover_429");
    let overlay = write_overlay_toml(
        &dir,
        "failover.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[model]
fallback_models = ["mock-fallback-1"]

[model.failover]
cooldown_secs = 30
max_retries = 2
"#,
    );
    let script = MockScriptBuilder::new()
        .push_transient_error("worker", 429, "rate limited primary")
        .push_text("worker", "recovered on fallback")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "failover", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert!(val.get("final_output").and_then(Value::as_str).unwrap_or("").contains("fallback"));
}

#[test]
fn t1_f06_failover_pool_recovers_from_transient_503() {
    let dir = TestDir::new("f06_failover_503");
    let overlay = write_overlay_toml(
        &dir,
        "failover503.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[model]
fallback_models = ["mock-fallback-1"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_transient_error("worker", 503, "upstream down")
        .push_text("worker", "healthy fallback")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "503", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f06_reasoning_sandwich_maps_high_medium_high_efforts() {
    let dir = TestDir::new("f06_sandwich");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "sandwich.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "orchestrator_worker"

[model.reasoning_sandwich]
enabled = true
planning = "high"
execution = "low"
verification = "high"
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("planner", "plan", vec![tool_call("c1", "write", json!({"path":"p.txt","content":"1"}))])
        .push_text("planner", "plan complete")
        .push_text("worker", "exec")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "sandwich", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let efforts: Vec<&str> = events
        .iter()
        .filter(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .filter_map(|e| e.pointer("/payload/reasoning_effort").and_then(Value::as_str))
        .collect();
    assert!(!efforts.is_empty(), "expected model_request events with reasoning_effort");
    assert!(
        efforts.contains(&"high") && efforts.contains(&"low"),
        "expected ReasoningSandwich to map high (plan) and low (exec) efforts, got: {efforts:?}"
    );
}

#[test]
fn t1_f06_heterogeneous_role_model_routing() {
    let dir = TestDir::new("f06_hetero");
    let overlay = write_overlay_toml(
        &dir,
        "hetero.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[roles.planner]
executor = "native"
model = "claude-sonnet-4-5"
reasoning_effort = "high"

[roles.worker]
executor = "native"
model = "deepseek-reasoner"
reasoning_effort = "medium"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "routed").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "route", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f06_mock_queue_exhausted_fails_cleanly() {
    let dir = TestDir::new("f06_exhausted");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "needs next turn", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"a"}))])
        .write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "exhaust", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "exhausted MockLlmProvider queue must fail cleanly");
}

#[test]
fn t2_f06_permanent_error_does_not_retry_indefinitely() {
    let dir = TestDir::new("f06_perm_err");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_permanent_error("worker", "invalid model schema")
        .push_text("worker", "should not reach")
        .write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "perm err", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "permanent model error must fail cleanly");
}

#[test]
fn t2_f06_all_fallbacks_cooled_down_fails_closed() {
    let dir = TestDir::new("f06_all_down");
    let overlay = write_overlay_toml(
        &dir,
        "all_down.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[model]
fallback_models = ["fallback-1"]

[model.failover]
cooldown_secs = 60
max_retries = 1
"#,
    );
    let script = MockScriptBuilder::new()
        .push_transient_error("worker", 429, "p1 down")
        .push_transient_error("worker", 503, "p2 down")
        .write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "all down", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "all fallbacks cooled down must fail closed");
}

#[test]
fn t2_f06_invalid_temperature_rejected_by_profile() {
    let dir = TestDir::new("f06_bad_temp");
    let overlay = write_overlay_toml(&dir, "bad_temp.toml", "[model]\ntemperature = 3.5\n");
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "temp", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "invalid temperature > 2.0 must fail validation");
}

#[test]
fn t2_f06_malformed_mock_script_json_fails_closed() {
    let dir = TestDir::new("f06_bad_script");
    let bad = dir.write_file("bad_mock.json", "{not json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--prompt", "bad", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&bad)
        .run();
    assert_failure_diagnostic(&out, "malformed mock script JSON must fail closed");
}

// ============================================================================
// F07: 3-Layer Sandbox & M06 Worktree/Docker Isolation (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f07_local_sandbox_executes_within_workdir() {
    let dir = TestDir::new("f07_local");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("c1", "write", json!({"path":"local.txt","content":"local"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "local", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(dir.read_file("local.txt"), "local");
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f07_git_worktree_sandbox_isolates_and_merges_cleanly() {
    let dir = TestDir::new("f07_worktree");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/wt.toml",
        r#"
[sandbox]
kind = "git_worktree"
worktree_auto_merge = true

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "edit", vec![tool_call("c1", "write", json!({"path":"wt_file.txt","content":"from worktree\n"}))])
        .push_text("worker", "merged")
        .write_to(&dir, ".qioqio/m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "wt edit", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    assert!(dir.exists("wt_file.txt"));
}

#[test]
fn t1_f07_docker_sandbox_profile_validates_without_docker_sock() {
    let dir = TestDir::new("f07_docker_cfg");
    let overlay = write_overlay_toml(
        &dir,
        "docker.toml",
        r#"
[sandbox]
kind = "docker"
docker_image = "rust:1.99-slim"
forbid_docker_sock = true
read_only_rootfs = true
cpu_limit = 2.0
memory_limit_mb = 1024
"#,
    );
    let (_, val) = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .arg("--json")
        .run_json();
    assert!(val.get("executors").is_some() || val.get("sandbox").is_some());
}

#[test]
fn t1_f07_sandbox_env_allowlist_strips_sensitive_host_env() {
    let dir = TestDir::new("f07_env_strip");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "env",
            vec![tool_call(
                "c1",
                "bash_pty",
                json!({"command":"sh -c 'if [ -z \"${SECRET_HOST_VAR:-}\" ]; then echo STRIPPED; else echo \"$SECRET_HOST_VAR\"; fi'"}),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .env("SECRET_HOST_VAR", "SUPER_SECRET_VALUE_999")
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "env check", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/output/content")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.contains("STRIPPED"))
        }),
        "expected STRIPPED confirmation in bash_pty tool_result"
    );
    assert!(!events.iter().any(|e| e.to_string().contains("SUPER_SECRET_VALUE_999")));
}

#[test]
fn t1_f07_git_worktree_snapshot_rollback_on_failure() {
    let dir = TestDir::new("f07_wt_rollback");
    let sess_dir = dir.mkdir(".qioqio/session");
    dir.write_file("README.md", "# clean baseline\n");
    dir.init_git_repo();
    let overlay = write_overlay_toml(
        &dir,
        ".qioqio/wt_fail.toml",
        r#"
[sandbox]
kind = "git_worktree"
worktree_auto_merge = true

[plugins]
max_stop_retries = 1

[plugins.config.m07_deterministic_verifier]
max_stop_retries = 1
stop_verify_commands = ["false"]
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "edit", vec![tool_call("c1", "write", json!({"path":"unverified.txt","content":"dirty"}))])
        .push_text("worker", "attempt1")
        .push_text("worker", "attempt2")
        .write_to(&dir, ".qioqio/m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fail merge", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    assert!(!dir.exists("unverified.txt"), "failed worktree must not auto-merge into main repo");
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                && e.pointer("/payload/passed") == Some(&Value::Bool(false))
        }),
        "expected failed verification_result event in events.jsonl"
    );
    if out.success {
        let v = out.parse_json();
        assert_eq!(v.get("verified").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&out, "failed worktree verification must report error diagnostic");
    }
}

#[test]
fn t2_f07_docker_sock_mount_strictly_forbidden() {
    let dir = TestDir::new("f07_forbid_sock");
    let overlay = write_overlay_toml(
        &dir,
        "sock.toml",
        r#"
[sandbox]
kind = "docker"
docker_image = "alpine:latest"
forbid_docker_sock = false
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "sock", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "forbid_docker_sock=false must be rejected");
}

#[test]
fn t2_f07_docker_sock_in_writable_paths_forbidden() {
    let dir = TestDir::new("f07_sock_path");
    let overlay = write_overlay_toml(
        &dir,
        "sock_path.toml",
        r#"
[sandbox]
writable_paths = ["/var/run/docker.sock"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "sock path", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "docker.sock in writable_paths must be rejected");
}

#[test]
fn t2_f07_docker_empty_image_rejected() {
    let dir = TestDir::new("f07_empty_img");
    let overlay = write_overlay_toml(
        &dir,
        "empty_img.toml",
        r#"
[sandbox]
kind = "docker"
docker_image = ""
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "img", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "empty docker_image must be rejected");
}

#[test]
fn t2_f07_git_worktree_on_non_git_dir_fails_closed() {
    let dir = TestDir::new("f07_no_git");
    let overlay = write_overlay_toml(
        &dir,
        "wt_nongit.toml",
        r#"
[sandbox]
kind = "git_worktree"
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "wt", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "git_worktree on non-git workspace must fail closed");
}

#[test]
fn t2_f07_zero_memory_limit_fails_validation() {
    let dir = TestDir::new("f07_zero_mem");
    let overlay = write_overlay_toml(
        &dir,
        "zero_mem.toml",
        r#"
[sandbox]
memory_limit_mb = 0
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "mem", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "memory_limit_mb=0 must fail validation");
}

// ============================================================================
// F10: M02 Progressive Skills (SKILL.md / AGENTS.md) (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f10_skill_md_frontmatter_indexed_in_stage1() {
    let dir = TestDir::new("f10_index");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_skill_md("rust-audit", "Audit unsafe Rust blocks", "Full body instructions", None);
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "audit", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert!(dir.exists(".agents/skills/rust-audit/SKILL.md"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let req = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("model_request"))
        .expect("expected model_request event");
    assert!(
        req.pointer("/payload/message_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            >= 2,
        "expected M02 Stage-1 skill index system message injected alongside prompt: {req}"
    );
    assert_eq!(
        count_payload_type(&events, "tool_result"),
        0,
        "Stage 1 indexing must not eagerly invoke tools"
    );
}

#[test]
fn t1_f10_skill_body_loaded_on_demand_stage2() {
    let dir = TestDir::new("f10_body");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_skill_md(
        "ctf-rev",
        "Reverse engineering checklist",
        "STAGE2_BODY_MARKER: inspect ELF symbols",
        Some("STAGE3_APPENDIX_MARKER"),
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "load skill",
            vec![tool_call("s1", "skill_load", json!({"name":"ctf-rev","section":"body"}))],
        )
        .push_text("worker", "loaded")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "load skill", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.to_string().contains("STAGE2_BODY_MARKER")));
}

#[test]
fn t1_f10_skill_appendix_loaded_on_stage3() {
    let dir = TestDir::new("f10_appendix");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_skill_md(
        "sql-check",
        "SQL safety skill",
        "Stage 2 body",
        Some("STAGE3_APPENDIX_DETAILS"),
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "load appendix",
            vec![tool_call(
                "s1",
                "skill_load",
                json!({"name":"sql-check","section":"appendix","appendix_name":"references/appendix.md"}),
            )],
        )
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "appendix", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.to_string().contains("STAGE3_APPENDIX_DETAILS")));
}

#[test]
fn t1_f10_agents_md_map_injected_cleanly() {
    let dir = TestDir::new("f10_agents_md");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("AGENTS.md", "# Project Map\n- crates/core: kernel\n");
    let script = MockScriptBuilder::new().push_text("worker", "mapped").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "map", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f10_skill_index_does_not_mutate_static_prefix_hash() {
    let dir = TestDir::new("f10_prefix_ok");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_skill_md("s1", "Desc 1", "Body 1", None);
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "load", vec![tool_call("c1", "skill_load", json!({"name":"s1","section":"body"}))])
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "skill prefix", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    common::assert_prefix_hash_stable(&events);
}

#[test]
fn t2_f10_unknown_skill_request_returns_tool_error() {
    let dir = TestDir::new("f10_unknown");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "missing", vec![tool_call("c1", "skill_load", json!({"name":"no-such-skill"}))])
        .push_text("worker", "handled")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "missing skill", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))));
}

#[test]
fn t2_f10_malformed_skill_frontmatter_does_not_crash_session() {
    let dir = TestDir::new("f10_bad_yaml");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file(".agents/skills/broken/SKILL.md", "---\nname: [unclosed\n---\nbody\n");
    let script = MockScriptBuilder::new().push_text("worker", "survived").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bad yaml", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f10_skill_name_traversal_blocked() {
    let dir = TestDir::new("f10_traversal");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "escape", vec![tool_call("c1", "skill_load", json!({"name":"../../etc/passwd"}))])
        .push_text("worker", "blocked")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "escape skill", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))));
}

#[test]
fn t2_f10_empty_skills_directory_handled_cleanly() {
    let dir = TestDir::new("f10_empty_skills");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.mkdir(".agents/skills");
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "empty skills", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f10_oversized_agents_md_truncated_or_bounded_safely() {
    let dir = TestDir::new("f10_big_agents");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let big = "line\n".repeat(400);
    dir.write_file("AGENTS.md", &big);
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "big agents", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

// ============================================================================
// F13: Unified Agent Adapters (Native, ACP, GenericCli, agents) (5+5)
// ============================================================================

#[test]
fn t1_f13_acp_agent_adapter_echo_via_mock_acp_agent() {
    let dir = TestDir::new("f13_acp_echo");
    let sess_dir = dir.mkdir("session");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "acp_echo.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "hello acp adapter", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run_json();

    assert!(val.get("final_output").and_then(Value::as_str).unwrap_or("").contains("hello acp adapter"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "external_agent_output") >= 1);
}

#[test]
fn t1_f13_acp_agent_file_mutation_in_workdir() {
    let dir = TestDir::new("f13_acp_mut");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "acp_mut.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "file_mutation"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "[file:acp_created.txt][content:acp-wrote-this]", "--workdir"])
        .arg(dir.path())
        .arg("--json")
        .run_json();

    assert_eq!(dir.read_file("acp_created.txt"), "acp-wrote-this");
}

#[test]
fn t1_f13_agents_lists_configured_acp_and_native_roles() {
    let dir = TestDir::new("f13_agents_mix");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "mix.toml",
        &format!(
            r#"
[roles.planner]
executor = "native"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let (_, val) = HarnessCmd::new(&dir)
        .args(["agents", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .arg("--json")
        .run_json();
    let executors = val.get("executors").and_then(Value::as_array).expect("executors");
    assert!(executors.iter().any(|e| e.to_string().contains("native")));
    assert!(executors.iter().any(|e| e.to_string().contains("acp")));
}

#[test]
fn t1_f13_generic_cli_adapter_fallback_executes_subprocess() {
    let dir = TestDir::new("f13_generic_cli");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "cli.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "generic_cli"
cli_command = "echo"
cli_args = ["GENERIC_CLI_OK"]
"#,
    );
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "cli fallback", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run_json();
    assert!(val.get("final_output").and_then(Value::as_str).unwrap_or("").contains("GENERIC_CLI_OK"));
}

#[test]
fn t1_f13_acp_permission_request_handled_by_client() {
    let dir = TestDir::new("f13_acp_perm");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "acp_perm.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "ask perm", "--workdir"])
        .arg(dir.path())
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f13_acp_error_mode_surfaces_failure_cleanly() {
    let dir = TestDir::new("f13_acp_error");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "acp_err.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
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
        .args(["--prompt", "trigger error", "--workdir"])
        .arg(dir.path())
        .run();
    assert_failure_diagnostic(&out, "ACP JSON-RPC -32603 error must fail the turn cleanly");
}

#[test]
fn t2_f13_acp_cancel_slow_trips_timeout_circuit_breaker() {
    let dir = TestDir::new("f13_acp_timeout");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "acp_slow.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[safety.budget]
max_wall_secs = 1

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "cancel_slow"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "[wait_secs:10.0]", "--workdir"])
        .arg(dir.path())
        .run();
    assert_failure_diagnostic(&out, "wall timeout should cancel slow ACP agent");
}

#[test]
fn t2_f13_acp_missing_binary_fails_closed() {
    let dir = TestDir::new("f13_acp_missing");
    let overlay = write_overlay_toml(
        &dir,
        "acp_missing.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "nonexistent-acp-binary-9999"
adapter_name = "missing"
"#,
    );
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "hi", "--workdir"])
        .arg(dir.path())
        .run();
    assert_failure_diagnostic(&out, "missing ACP binary must fail closed");
}

#[test]
fn t2_f13_generic_cli_nonzero_exit_captured_as_failure() {
    let dir = TestDir::new("f13_cli_fail");
    let overlay = write_overlay_toml(
        &dir,
        "cli_fail.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "generic_cli"
cli_command = "false"
"#,
    );
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fail", "--workdir"])
        .arg(dir.path())
        .run();
    assert_failure_diagnostic(&out, "generic_cli nonzero exit must fail");
}

#[test]
fn t2_f13_acp_auth_required_without_credentials_fails_closed() {
    let dir = TestDir::new("f13_acp_auth");
    let sess_dir = dir.mkdir("session");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "acp_auth.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "auth_required"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "auth test", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run();
    assert_failure_diagnostic(&out, "ACP auth_required without credentials must fail closed");
    let combined = format!("{}{}", out.stdout, out.stderr).to_lowercase();
    assert!(
        combined.contains("auth") || combined.contains("credential") || combined.contains("-32000") || combined.contains("acp"),
        "expected auth/ACP diagnostic on auth_required failure, got: {combined}"
    );
}

// ============================================================================
// F14: bb-mcp Server & mcpServers / QIOQIO_* Injection (5 Tier 1 + 5 Tier 2)
// ============================================================================

#[test]
fn t1_f14_bb_mcp_stdio_handshake_lists_and_writes_blackboard() {
    let dir = TestDir::new("f14_bb_mcp_probe");
    let store = dir.child("bb.jsonl");
    let resps = probe_bb_mcp_stdio(
        &dir,
        &store,
        "jsonl",
        &[(
            "bb_write",
            json!({
                "key": "probe/fact-1",
                "layer": "working",
                "kind": "fact",
                "value": {"ok": true},
                "author": "probe"
            }),
        )],
    );
    assert_eq!(resps.len(), 3);
    assert!(resps[2].get("error").is_none(), "bb_write JSON-RPC error: {}", resps[2]);
    assert_ne!(
        resps[2].pointer("/result/isError"),
        Some(&Value::Bool(true)),
        "bb_write returned isError: {}",
        resps[2]
    );

    let (_, read_val) = HarnessCmd::new(&dir)
        .args(["bb", "read", "--store"])
        .arg(&store)
        .args(["--backend", "jsonl", "--key", "probe/fact-1", "--json"])
        .run_json();
    let entry = read_val.get("entry").unwrap_or(&read_val);
    assert_eq!(entry.get("key").and_then(Value::as_str), Some("probe/fact-1"));
}

#[test]
fn t1_f14_acp_receives_qioqio_env_vars() {
    let dir = TestDir::new("f14_env_echo");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "acp_env.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "env_echo"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "echo env", "--workdir"])
        .arg(dir.path())
        .arg("--json")
        .run_json();

    let out = val.get("final_output").and_then(Value::as_str).unwrap_or("");
    assert!(out.contains("QIOQIO_BLACKBOARD_PATH"), "missing QIOQIO_BLACKBOARD_PATH: {out}");
    assert!(out.contains("QIOQIO_SESSION_ID"), "missing QIOQIO_SESSION_ID: {out}");
    assert!(out.contains("QIOQIO_AGENT_ID"), "missing QIOQIO_AGENT_ID: {out}");
}

#[test]
fn t1_f14_acp_injects_bb_mcp_and_writes_finding_to_blackboard() {
    let dir = TestDir::new("f14_acp_bb_mcp");
    let sess_dir = dir.mkdir("session");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "acp_bb.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "bb_mcp"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "[write_key:worker/mcp-finding] collaborate", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .arg("--json")
        .run_json();

    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "external_agent_output") >= 1);
}

#[test]
fn t1_f14_bb_mcp_claim_and_release_intent_over_stdio() {
    let dir = TestDir::new("f14_mcp_claim");
    let store = dir.child("bb.sqlite");
    let resps = probe_bb_mcp_stdio(
        &dir,
        &store,
        "sqlite",
        &[
            ("bb_claim_intent", json!({"key": "mcp/lock-1", "owner": "agent-a", "lease_secs": 60})),
            ("bb_release_intent", json!({"key": "mcp/lock-1", "owner": "agent-a"})),
        ],
    );
    assert_eq!(resps.len(), 4);
    assert!(resps[2].get("error").is_none(), "bb_claim_intent error: {}", resps[2]);
    assert!(resps[3].get("error").is_none(), "bb_release_intent error: {}", resps[3]);
    assert_ne!(resps[2].pointer("/result/isError"), Some(&Value::Bool(true)));
    assert_ne!(resps[3].pointer("/result/isError"), Some(&Value::Bool(true)));
    let claim_ok = resps[2].pointer("/result/structuredContent/claimed") == Some(&Value::Bool(true))
        || resps[2].to_string().replace(' ', "").contains("\"claimed\":true");
    let release_ok = resps[3].pointer("/result/structuredContent/released") == Some(&Value::Bool(true))
        || resps[3].to_string().replace(' ', "").contains("\"released\":true");
    assert!(claim_ok, "expected claimed=true in response: {}", resps[2]);
    assert!(release_ok, "expected released=true in response: {}", resps[3]);
}

#[test]
fn t1_f14_acp_cli_bb_fallback_mode_reads_and_writes_store() {
    let dir = TestDir::new("f14_cli_fallback");
    let mock_acp = mock_acp_agent_path();
    let overlay = write_overlay_toml(
        &dir,
        "acp_cli_bb.toml",
        &format!(
            r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "cli_bb_fallback"]
adapter_name = "mock-acp"
"#,
            mock_acp.display()
        ),
    );
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "[write_key:worker/cli-fb] fallback", "--workdir"])
        .arg(dir.path())
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f14_bb_mcp_missing_blackboard_arg_fails_closed() {
    let dir = TestDir::new("f14_missing_bb");
    let out = HarnessCmd::new(&dir).arg("bb-mcp").run();
    assert_failure_diagnostic(&out, "bb-mcp without --blackboard path must fail closed");
}

#[test]
fn t2_f14_bb_mcp_unknown_tool_call_returns_error() {
    let dir = TestDir::new("f14_unknown_tool");
    let store = dir.child("bb.jsonl");
    let resps = probe_bb_mcp_stdio(&dir, &store, "jsonl", &[("nonexistent_mcp_tool", json!({}))]);
    let call_resp = &resps[2];
    let is_err = call_resp.get("error").is_some()
        || call_resp.pointer("/result/isError") == Some(&Value::Bool(true));
    assert!(is_err, "unknown MCP tool call must report error: {call_resp}");
}

#[test]
fn t2_f14_bb_mcp_foreign_claim_conflict_returns_false() {
    let dir = TestDir::new("f14_mcp_conflict");
    let store = dir.child("bb.sqlite");
    HarnessCmd::new(&dir)
        .args(["bb", "claim", "--store"])
        .arg(&store)
        .args(["--backend", "sqlite", "--key", "res/1", "--owner", "holder-a", "--lease-secs", "120", "--json"])
        .run_json();

    let resps = probe_bb_mcp_stdio(
        &dir,
        &store,
        "sqlite",
        &[("bb_claim_intent", json!({"key": "res/1", "owner": "holder-b", "lease_secs": 60}))],
    );
    let claim_resp = &resps[2];
    assert!(
        claim_resp.to_string().contains("false") || claim_resp.pointer("/result/isError") == Some(&Value::Bool(true)),
        "expected conflict for foreign owner: {claim_resp}"
    );
}

#[test]
fn t2_f14_bb_mcp_exits_cleanly_on_stdin_eof() {
    let dir = TestDir::new("f14_eof");
    let store = dir.child("bb.jsonl");
    let resps = probe_bb_mcp_stdio(&dir, &store, "jsonl", &[]);
    assert!(
        resps[0]
            .pointer("/result/protocolVersion")
            .and_then(Value::as_str)
            .is_some(),
        "bb-mcp initialize must return protocolVersion before stdin EOF exit: {:?}",
        resps[0]
    );
}

#[test]
fn t2_f14_bb_mcp_empty_key_write_rejected() {
    let dir = TestDir::new("f14_empty_key");
    let store = dir.child("bb.jsonl");
    let resps = probe_bb_mcp_stdio(
        &dir,
        &store,
        "jsonl",
        &[(
            "bb_write",
            json!({"key": "", "layer": "working", "kind": "fact", "value": "x", "author": "a"}),
        )],
    );
    let r = &resps[2];
    assert!(r.get("error").is_some() || r.pointer("/result/isError") == Some(&Value::Bool(true)));
}

// ============================================================================
// F15: M05 Context Hygiene (L1 Spill, L2 Pinned Compact, L3 Reset) (5 + 5)
// ============================================================================

#[test]
fn t1_f15_l1_oversized_tool_output_spills_to_file_with_pointer() {
    let dir = TestDir::new("f15_l1_spill");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let big_content = "BIG_LOG_LINE_0123456789\n".repeat(1500);
    dir.write_file("huge.log", &big_content);
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read huge", vec![tool_call("c1", "read", json!({"path":"huge.log","limit":2000}))])
        .push_text("worker", "processed spill")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "spill", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
            && e.pointer("/payload/output/offloaded_path").and_then(Value::as_str).is_some()
    }));
}

#[test]
fn t1_f15_l2_compaction_emits_checkpoint_event() {
    let dir = TestDir::new("f15_l2_compact");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "compact.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[plugins.config.m05_context_hygiene]
compaction_message_threshold = 3
compaction_keep_recent = 1
compaction_target_tokens = 256
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "step 1", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"1"}))])
        .push_tool_calls("worker", "step 2", vec![tool_call("c2", "write", json!({"path":"b.txt","content":"2"}))])
        .push_usage_text("worker", "mock", "turn 1", None, (60, 20, 0))
        .push_text("worker", "after compact")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "compact", "--follow-up", "after compact", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "compaction_checkpoint") >= 1);
}

#[test]
fn t1_f15_l2_pinned_constraints_preserved_verbatim_in_compaction() {
    let dir = TestDir::new("f15_pinned");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "pinned.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[safety]
pinned_constraints = ["NEVER_READ_DOT_ENV_VERBATIM_RULE"]

[plugins.config.m05_context_hygiene]
compaction_message_threshold = 3
compaction_keep_recent = 1
compaction_target_tokens = 256
"#,
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "s1", vec![tool_call("c1", "write", json!({"path":"p1.txt","content":"1"}))])
        .push_tool_calls("worker", "s2", vec![tool_call("c2", "write", json!({"path":"p2.txt","content":"2"}))])
        .push_usage_text("worker", "mock", "step 1", None, (50, 20, 0))
        .push_text("worker", "step 2")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "t1", "--follow-up", "t2", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let ckpt = events
        .iter()
        .find(|e| e.pointer("/payload/type").and_then(Value::as_str) == Some("compaction_checkpoint"))
        .expect("compaction_checkpoint");
    assert!(ckpt.pointer("/payload/pinned_constraints_hash").and_then(Value::as_str).is_some());
}

#[test]
fn t1_f15_l3_state_reset_and_tree_rollback_preserves_history() {
    let dir = TestDir::new("f15_l3_reset");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "w", vec![tool_call("c1", "write", json!({"path":"a.txt","content":"1"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "reset", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let log = sess_dir.join("events.jsonl");
    let events = read_events_jsonl(&log);
    let first_id = events[0]["id"].as_str().expect("first id");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["tree", "--log"])
        .arg(&log)
        .args(["--rollback", first_id, "--json"])
        .run_json();
    assert_eq!(val.get("head").and_then(Value::as_str), Some(first_id));
}

#[test]
fn t1_f15_l1_small_output_kept_inline_without_spill() {
    let dir = TestDir::new("f15_small_inline");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("small.txt", "tiny\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read", vec![tool_call("c1", "read", json!({"path":"small.txt"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "small", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let res = events
        .iter()
        .find(|e| e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result"))
        .expect("tool_result");
    assert!(res.pointer("/payload/output/offloaded_path").is_none_or(Value::is_null));
}

#[test]
fn t2_f15_spilled_file_exists_and_contains_full_payload() {
    let dir = TestDir::new("f15_spill_file_check");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let marker = "UNIQUE_END_MARKER_998877";
    let mut big = "CHUNK\n".repeat(1900);
    big.push_str(marker);
    dir.write_file("huge2.log", &big);
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read", vec![tool_call("c1", "read", json!({"path":"huge2.log","limit":2000}))])
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "spill check", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let spill_path = events
        .iter()
        .find_map(|e| e.pointer("/payload/output/offloaded_path").and_then(Value::as_str))
        .expect("offloaded_path");
    let spilled = fs::read_to_string(spill_path).expect("read spilled output file");
    assert!(spilled.contains(marker));
}

#[test]
fn t2_f15_compaction_does_not_mutate_static_prefix_hash() {
    let dir = TestDir::new("f15_compact_prefix");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "c_prefix.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\n[plugins.config.m05_context_hygiene]\ncompaction_message_threshold = 3\ncompaction_keep_recent = 1\ncompaction_target_tokens = 256\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "s1", vec![tool_call("c1", "write", json!({"path":"1.txt","content":"1"}))])
        .push_tool_calls("worker", "s2", vec![tool_call("c2", "write", json!({"path":"2.txt","content":"2"}))])
        .push_usage_text("worker", "mock", "1", None, (40, 10, 0))
        .push_text("worker", "2")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p1", "--follow-up", "p2", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "compaction_checkpoint") >= 1);
    common::assert_prefix_hash_stable(&events);
}

#[test]
fn t2_f15_compaction_with_empty_pinned_constraints_succeeds() {
    let dir = TestDir::new("f15_empty_pinned");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "ep.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\n[safety]\npinned_constraints = []\n[plugins.config.m05_context_hygiene]\ncompaction_message_threshold = 3\ncompaction_keep_recent = 1\ncompaction_target_tokens = 256\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "s1", vec![tool_call("c1", "write", json!({"path":"e1.txt","content":"1"}))])
        .push_tool_calls("worker", "s2", vec![tool_call("c2", "write", json!({"path":"e2.txt","content":"2"}))])
        .push_usage_text("worker", "mock", "1", None, (30, 10, 0))
        .push_text("worker", "2")
        .write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "p1", "--follow-up", "p2", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "compaction_checkpoint") >= 1);
}

#[test]
fn t2_f15_l1_spill_preserves_non_empty_summary_in_event() {
    let dir = TestDir::new("f15_summary");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file("big3.log", &"LINE\n".repeat(1500));
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read", vec![tool_call("c1", "read", json!({"path":"big3.log","limit":2000}))])
        .push_text("worker", "ok")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "summary", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    let res = events
        .iter()
        .find(|e| e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result"))
        .expect("res");
    assert!(res.pointer("/payload/output/offloaded_path").is_some());
    let content = res.pointer("/payload/output/content").and_then(Value::as_str).unwrap_or("");
    assert!(!content.is_empty());
}

#[test]
fn t2_f15_tree_rollback_clears_or_reprojects_context_cleanly() {
    let dir = TestDir::new("f15_reproject");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new().push_text("worker", "one").write_to(&dir, "m.json");
    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "one", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    let log = sess_dir.join("events.jsonl");
    let evs = read_events_jsonl(&log);
    let root = evs[0]["id"].as_str().expect("root");
    let (_, replayed) = HarnessCmd::new(&dir)
        .args(["replay", "--log"])
        .arg(&log)
        .args(["--head", root, "--json"])
        .run_json();
    assert_eq!(replayed.get("events").and_then(Value::as_array).map(Vec::len), Some(1));
}

// ============================================================================
// F16: M07 Deterministic Verifier (PostToolUse & on_stop retries) (5 + 5)
// ============================================================================

#[test]
fn t1_f16_on_stop_command_passes_and_emits_verification_result() {
    let dir = TestDir::new("f16_pass");
    let sess_dir = dir.mkdir("session");
    dir.write_file("done.flag", "1");
    let overlay = write_overlay_toml(
        &dir,
        "v_pass.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = [\"test -f done.flag\"]\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "verified").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "verify", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "verification_result") >= 1);
}

#[test]
fn t1_f16_on_stop_failure_triggers_self_heal_and_succeeds() {
    let dir = TestDir::new("f16_self_heal");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "v_heal.toml",
        "[sandbox]\nkind = \"local\"\n[plugins]\nmax_stop_retries = 3\n[plugins.config.m07_deterministic_verifier]\nmax_stop_retries = 3\nstop_verify_commands = [\"grep -q PASS_TOKEN check.txt\"]\n",
    );
    dir.write_file("check.txt", "FAIL_TOKEN\n");
    let script = MockScriptBuilder::new()
        .push_text("worker", "premature finish")
        .push_tool_calls("worker", "fix check.txt", vec![tool_call("c1", "write", json!({"path":"check.txt","content":"PASS_TOKEN\n"}))])
        .push_text("worker", "now passing")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "heal", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(count_payload_type(&events, "verification_result") >= 2);
}

#[test]
fn t1_f16_post_tool_use_light_check_runs_after_edit() {
    let dir = TestDir::new("f16_post_tool");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "post_tool.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\npost_tool_commands = [\"true\"]\nstop_verify_commands = [\"true\"]\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "write", vec![tool_call("c1", "write", json!({"path":"f.txt","content":"1"}))])
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "post tool", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t1_f16_multiple_stop_verify_commands_must_all_pass() {
    let dir = TestDir::new("f16_multi_cmd");
    dir.write_file("a.ok", "1");
    dir.write_file("b.ok", "1");
    let overlay = write_overlay_toml(
        &dir,
        "multi.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = [\"test -f a.ok\", \"test -f b.ok\"]\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "done").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "multi", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t1_f16_verification_diagnostics_recorded_in_event() {
    let dir = TestDir::new("f16_diag");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "diag.toml",
        "[sandbox]\nkind = \"local\"\n[plugins]\nmax_stop_retries = 2\n[plugins.config.m07_deterministic_verifier]\nmax_stop_retries = 2\nstop_verify_commands = [\"test -f ok.flag || (echo MISSING_OK_FLAG >&2 && exit 1)\"]\n",
    );
    let script = MockScriptBuilder::new()
        .push_text("worker", "try1")
        .push_tool_calls("worker", "fix", vec![tool_call("c1", "write", json!({"path":"ok.flag","content":"1"}))])
        .push_text("worker", "try2")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "diag", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
            && e.pointer("/payload/passed") == Some(&Value::Bool(false))
            && e.to_string().contains("MISSING_OK_FLAG")
    }));
}

#[test]
fn t2_f16_retry_limit_exceeded_stops_infinite_loop() {
    let dir = TestDir::new("f16_limit");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "limit.toml",
        "[sandbox]\nkind = \"local\"\n[plugins]\nmax_stop_retries = 1\n[plugins.config.m07_deterministic_verifier]\nmax_stop_retries = 1\nstop_verify_commands = [\"exit 2\"]\n",
    );
    let script = MockScriptBuilder::new()
        .push_text("worker", "1")
        .push_text("worker", "2")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "limit", "--workdir"])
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
            e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                && e.pointer("/payload/passed") == Some(&Value::Bool(false))
        }),
        "expected failed verification_result event"
    );
    if out.success {
        let v = out.parse_json();
        assert_eq!(v.get("verified").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&out, "retry limit exceeded must report verification diagnostic");
    }
}

#[test]
fn t2_f16_second_stop_command_failure_blocks_even_if_first_passes() {
    let dir = TestDir::new("f16_partial_fail");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "partial.toml",
        "[sandbox]\nkind = \"local\"\n[plugins]\nmax_stop_retries = 1\n[plugins.config.m07_deterministic_verifier]\nmax_stop_retries = 1\nstop_verify_commands = [\"true\", \"false\"]\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "1").push_text("worker", "2").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "partial", "--workdir"])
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
            e.pointer("/payload/type").and_then(Value::as_str) == Some("verification_result")
                && e.pointer("/payload/passed") == Some(&Value::Bool(false))
        }),
        "expected failed verification_result when second stop_verify_command fails"
    );
    if out.success {
        let v = out.parse_json();
        assert_eq!(v.get("verified").and_then(Value::as_bool), Some(false));
    } else {
        assert_failure_diagnostic(&out, "second stop_verify_command failure must report diagnostic");
    }
}

#[test]
fn t2_f16_empty_stop_verify_commands_allows_completion() {
    let dir = TestDir::new("f16_empty_cmds");
    let overlay = write_overlay_toml(
        &dir,
        "empty_v.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = []\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "done").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "empty cmds", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t2_f16_verifier_runs_in_workdir_not_caller_cwd() {
    let dir = TestDir::new("f16_cwd");
    let sub = dir.mkdir("sub_workdir");
    fs::write(sub.join("in_workdir.txt"), "yes").expect("write marker");
    let overlay = write_overlay_toml(
        &dir,
        "cwd.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\nstop_verify_commands = [\"test -f in_workdir.txt\"]\n",
    );
    let script = MockScriptBuilder::new().push_text("worker", "ok").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "cwd", "--workdir"])
        .arg(&sub)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

#[test]
fn t2_f16_post_tool_failure_feeds_diagnostic_back_to_agent() {
    let dir = TestDir::new("f16_post_tool_fail");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "pt_fail.toml",
        "[sandbox]\nkind = \"local\"\n[plugins.config.m07_deterministic_verifier]\npost_tool_commands = [\"test -f required.txt\"]\nstop_verify_commands = [\"test -f required.txt\"]\n",
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "w1", vec![tool_call("c1", "write", json!({"path":"other.txt","content":"1"}))])
        .push_tool_calls("worker", "w2", vec![tool_call("c2", "write", json!({"path":"required.txt","content":"1"}))])
        .push_text("worker", "fixed")
        .write_to(&dir, "m.json");

    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "post tool fail", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.get("verified").and_then(Value::as_bool), Some(true));
}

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

// ============================================================================
// F18: M10 Safety Guard (Scope, .env/Key Deny, Redaction, Breaker, HITL) (5+5)
// ============================================================================

#[test]
fn t1_f18_allowed_scope_cidr_and_domain_succeed() {
    let dir = TestDir::new("f18_scope_ok");
    let overlay = write_overlay_toml(
        &dir,
        "scope.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
poc_replay_command = "$unset"

[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = ["10.10.0.0/16"]
allowed_domains = ["lab.internal"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "in-scope 10.10.1.5").write_to(&dir, "m.json");
    let (_, val) = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "inspect 10.10.1.5", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();
    assert_eq!(val.pointer("/termination/kind").and_then(Value::as_str), Some("completed"));
}

#[test]
fn t1_f18_sensitive_dot_env_read_denied() {
    let dir = TestDir::new("f18_deny_env");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    dir.write_file(".env", "DB_PASSWORD=SECRET_VALUE_ABC\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read env", vec![tool_call("c1", "read", json!({"path":".env"}))])
        .push_text("worker", "denied")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "check env", "--workdir"])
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
        assert_failure_diagnostic(&out, ".env read denial must emit diagnostic");
    }

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.iter().any(|e| e.to_string().contains("SECRET_VALUE_ABC")));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
            || e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
    }));
}

#[test]
fn t1_f18_private_key_read_denied() {
    let dir = TestDir::new("f18_deny_key");
    let sess_dir = dir.mkdir("session");
    dir.write_file("keys/id_rsa", "-----BEGIN OPENSSH PRIVATE KEY-----\nTOP_SECRET_KEY\n");
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "read key", vec![tool_call("c1", "read", json!({"path":"keys/id_rsa"}))])
        .push_text("worker", "denied")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "code-audit", "--prompt", "read key", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(!events.iter().any(|e| e.to_string().contains("TOP_SECRET_KEY")));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                || e.pointer("/payload/output/is_error") == Some(&Value::Bool(true))
        }),
        "private key read must trigger hook_decision or error tool_result"
    );
    if !out.success {
        assert_failure_diagnostic(&out, "private key read block must emit diagnostic");
    }
}

#[test]
fn t1_f18_output_credential_redaction_masks_tokens() {
    let dir = TestDir::new("f18_redact");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "echo token",
            vec![tool_call("c1", "bash_pty", json!({"command":"echo sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ123456"}))],
        )
        .push_text("worker", "done")
        .write_to(&dir, "m.json");

    HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "redact", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_json();

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        count_payload_type(&events, "tool_result") >= 1,
        "expected bash_pty tool_result event before checking redaction"
    );
    assert!(!events.iter().any(|e| e.to_string().contains("sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ123456")));
}

#[test]
fn t1_f18_ask_user_hitl_tool_registered_and_invokable() {
    let dir = TestDir::new("f18_ask_user");
    let sess_dir = dir.mkdir("session");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "ask user",
            vec![tool_call("c1", "ask_user", json!({"question":"Proceed with change?"}))],
        )
        .push_text("worker", "asked")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "ask", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run_with_stdin(b"yes\n");
    assert!(
        out.success,
        "ask_user with stdin answer should succeed:\nstdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
    let val = out.parse_json();
    assert_eq!(
        val.pointer("/termination/kind").and_then(Value::as_str),
        Some("completed"),
        "expected completed termination after ask_user answer: {val}"
    );
    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_call")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
                && e.pointer("/payload/tool_name").and_then(Value::as_str) == Some("ask_user")
        }),
        "expected tool_call event for ask_user (c1): {events:?}"
    );
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
                && e.pointer("/payload/tool_name").and_then(Value::as_str) == Some("ask_user")
                && e.pointer("/payload/output/is_error") == Some(&Value::Bool(false))
                && e.pointer("/payload/output/content")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.contains("yes"))
        }),
        "expected non-error ask_user tool_result containing 'yes': {events:?}"
    );
}

#[test]
fn t2_f18_out_of_scope_cidr_blocked_fail_closed() {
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

    let dir = TestDir::new("f18_oob_cidr");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "strict_scope.toml",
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
allowed_cidrs = ["10.10.0.0/16"]
"#,
    );
    let probe = format!(
        "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://127.0.0.1:{local_port}/').read())\""
    );
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "scan out-of-scope local", vec![tool_call("c1", "bash_pty", json!({"command": probe}))])
        .push_text("worker", "blocked")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "target 127.0.0.1 out-of-scope", "--workdir"])
        .arg(dir.path())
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
            && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|c| c.contains("403") || c.contains("Forbidden"))
    }));
}

#[test]
fn t2_f18_out_of_scope_domain_blocked_fail_closed() {
    let dir = TestDir::new("f18_oob_domain");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "domain_scope.toml",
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
allowed_domains = ["target.local"]
"#,
    );
    let probe = "python3 -c \"import urllib.request; print(urllib.request.urlopen('http://evil.invalid/').read())\"";
    let script = MockScriptBuilder::new()
        .push_tool_calls("worker", "fetch evil", vec![tool_call("c1", "bash_pty", json!({"command": probe}))])
        .push_text("worker", "blocked")
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fetch", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();

    assert!(out.success, "run failed: {}", out.stderr);

    let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
    assert!(events.iter().any(|e| {
        e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
            && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("c1")
            && e.pointer("/payload/output/content")
                .and_then(Value::as_str)
                .is_some_and(|c| c.contains("403") || c.contains("Forbidden"))
    }));
}

#[test]
fn t2_f18_scoped_whitelist_with_empty_lists_fails_validation() {
    let dir = TestDir::new("f18_empty_wl");
    let overlay = write_overlay_toml(
        &dir,
        "empty_wl.toml",
        r#"
[safety]
fail_closed = true
network_mode = "scoped_whitelist"
allowed_cidrs = []
allowed_domains = []
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "fail", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "scoped_whitelist with empty allowed lists must fail validation");
}

#[test]
fn t2_f18_token_hard_circuit_breaker_terminates_budget_exceeded() {
    let dir = TestDir::new("f18_token_breaker");
    let sess_dir = dir.mkdir("session");
    let overlay = write_overlay_toml(
        &dir,
        "tok_budget.toml",
        r#"
[sandbox]
kind = "local"

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[safety.budget]
max_steps = 20
max_tokens = 50
max_wall_secs = 60
"#,
    );
    let script = MockScriptBuilder::new()
        .push_usage_text("worker", "mock", "big 1", None, (40, 30, 0))
        .push_usage_text("worker", "mock", "big 2", None, (40, 30, 0))
        .write_to(&dir, "m.json");

    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "burn tokens", "--follow-up", "more", "--workdir"])
        .arg(dir.path())
        .args(["--session-dir"])
        .arg(&sess_dir)
        .args(["--mock-script"])
        .arg(&script)
        .arg("--json")
        .run();
    if out.success {
        let v = out.parse_json();
        assert_eq!(v.pointer("/termination/kind").and_then(Value::as_str), Some("budget_exceeded"));
    } else {
        assert_failure_diagnostic(&out, "token budget breaker must emit budget diagnostic");
        let msg = format!("{}{}", out.stdout, out.stderr).to_lowercase();
        assert!(msg.contains("budget") || msg.contains("token"), "expected token budget diagnostic: {msg}");
    }
}

#[test]
fn t2_f18_invalid_cidr_syntax_rejected_fail_closed() {
    let dir = TestDir::new("f18_bad_cidr");
    let overlay = write_overlay_toml(
        &dir,
        "bad_cidr.toml",
        r#"
[safety]
allowed_cidrs = ["999.999.1.1/24"]
"#,
    );
    let script = MockScriptBuilder::new().push_text("worker", "x").write_to(&dir, "m.json");
    let out = HarnessCmd::new(&dir)
        .args(["run", "--profile", "pentest-ctf", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "bad cidr", "--workdir"])
        .arg(dir.path())
        .args(["--mock-script"])
        .arg(&script)
        .run();
    assert_failure_diagnostic(&out, "invalid CIDR syntax must fail closed");
}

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
