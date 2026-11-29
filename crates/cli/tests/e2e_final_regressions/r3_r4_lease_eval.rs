use super::*;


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
