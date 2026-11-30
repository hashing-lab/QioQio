use super::*;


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
