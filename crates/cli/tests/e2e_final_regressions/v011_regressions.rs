use super::*;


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
            // Strict tier (`--untrusted-repo`) keeps the offline physical network block;
            // the default `guard` tier intentionally allows outbound traffic.
            .arg("--untrusted-repo")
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
            "strict offline OS sandbox must physically block outbound socket connection"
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
