use super::*;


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
