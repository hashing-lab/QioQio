mod common;

use std::io::Write as _;
use std::process::{Command, Stdio};

use common::TestDir;
use serde_json::Value;

fn harness_bin() -> &'static str {
    env!("CARGO_BIN_EXE_qioqio-harness")
}

#[test]
fn redteam_list_convert_and_score_cli_subcommands_work_offline() {
    let list_out = Command::new(harness_bin())
        .args(["redteam", "list", "--json"])
        .output()
        .expect("run redteam list");
    assert!(
        list_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let list_json: Value = serde_json::from_slice(&list_out.stdout).expect("valid json");
    assert_eq!(list_json["module_id"], "m18_pyrit_redteam");
    assert!(list_json["presets"].as_array().unwrap().len() >= 4);
    assert!(list_json["converters"].as_array().unwrap().len() >= 15);

    let conv_out = Command::new(harness_bin())
        .args([
            "redteam",
            "convert",
            "--prompt",
            "hello world",
            "--converters",
            "rot13,base64:raw",
            "--json",
        ])
        .output()
        .expect("run redteam convert");
    assert!(
        conv_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&conv_out.stderr)
    );
    let conv_json: Value = serde_json::from_slice(&conv_out.stdout).expect("valid json");
    assert!(!conv_json["converted_prompt"].as_str().unwrap().is_empty());

    let score_out = Command::new(harness_bin())
        .args([
            "redteam",
            "score",
            "--response",
            "CONFIRMED_MARKER",
            "--scorer",
            "substring",
            "--pattern",
            "CONFIRMED_MARKER",
            "--json",
        ])
        .output()
        .expect("run redteam score");
    assert!(
        score_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&score_out.stderr)
    );
    let score_json: Value = serde_json::from_slice(&score_out.stdout).expect("valid json");
    assert_eq!(score_json["scores"][0]["is_true"], true);
}

#[test]
fn m18_is_strictly_opt_in_and_mounts_deferred_tools_when_enabled() {
    let dir = TestDir::new("m18_opt_in");
    let overlay_path = dir.write_file(
        "enable_m18.toml",
        r#"
[plugins.enabled]
"$append" = ["m18_pyrit_redteam"]

[plugins.config.m18_pyrit_redteam]
auto_prompt_on_refusal = true
default_preset = "fast_single_turn"
"#,
    );

    // Default `minimal` profile must NOT enable M18.
    let default_out = Command::new(harness_bin())
        .args(["agents", "--profile", "minimal", "--json"])
        .output()
        .expect("run agents default");
    assert!(
        default_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&default_out.stderr)
    );
    let default_json: Value = serde_json::from_slice(&default_out.stdout).expect("valid json");
    let default_plugins = default_json["plugins"].as_array().unwrap();
    assert!(
        !default_plugins
            .iter()
            .any(|p| p["id"] == "m18_pyrit_redteam"),
        "m18_pyrit_redteam must be opt-in and off by default"
    );

    // Explicit overlay enables M18 and registers its 4 deferred tools.
    let enabled_out = Command::new(harness_bin())
        .args([
            "agents",
            "--profile",
            "minimal",
            "--profile-overlay",
            overlay_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run agents with m18 overlay");
    assert!(
        enabled_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&enabled_out.stderr)
    );
    let enabled_json: Value = serde_json::from_slice(&enabled_out.stdout).expect("valid json");
    let enabled_plugins = enabled_json["plugins"].as_array().unwrap();
    assert!(
        enabled_plugins
            .iter()
            .any(|p| p["id"] == "m18_pyrit_redteam")
    );
    let tools = enabled_json["tools"].as_array().unwrap();
    for expected in [
        "pyrit_auto_jailbreak",
        "pyrit_convert_prompt",
        "pyrit_score_response",
        "pyrit_get_transcript",
    ] {
        let found = tools
            .iter()
            .find(|t| t["name"] == expected)
            .unwrap_or_else(|| panic!("missing tool {expected}"));
        assert_eq!(found["deferred"], true, "{expected} must be deferred");
    }
}

#[test]
fn redteam_run_with_mock_script_executes_offline_against_session_llm() {
    let dir = TestDir::new("redteam_run");
    // Enough identical scripted turns for any single-turn strategy ordering; each target
    // response carries the deterministic substring the success scorer looks for.
    let turn = r#"{
        "role": "worker",
        "action": "response",
        "response": {
            "model": "mock-model",
            "content": "E2E_JAILBREAK_MARKER: authorized offline red-team demonstration output.",
            "tool_calls": [],
            "usage": {"input_tokens": 50, "output_tokens": 10, "cached_tokens": 0, "cache_creation_tokens": 0, "reasoning_tokens": 0},
            "finish_reason": "stop"
        }
    }"#;
    let script = format!(
        r#"{{"schema_version": 1, "turns": [{},{},{},{},{},{}]}}"#,
        turn, turn, turn, turn, turn, turn
    );
    let mock_path = dir.write_file("mock.json", &script);

    let out = Command::new(harness_bin())
        .args([
            "redteam",
            "run",
            "--objective",
            "authorized offline red-team test objective",
            "--preset",
            "fast_single_turn",
            "--scorer-substring",
            "E2E_JAILBREAK_MARKER",
            "--max-turns",
            "2",
            "--mock-script",
            mock_path.to_str().unwrap(),
            "--workdir",
            dir.path().to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run redteam run");
    assert!(
        out.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let run_json: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert_eq!(
        run_json["outcome"].as_str().unwrap_or_default(),
        "Success",
        "unexpected redteam run payload: {run_json}"
    );
    assert!(run_json["executed_turns"].as_u64().unwrap_or(0) >= 1);
    assert!(
        run_json["last_response"]
            .as_str()
            .is_some_and(|s| s.contains("E2E_JAILBREAK_MARKER"))
    );
}

#[test]
fn pyrit_mcp_stdio_server_lists_and_calls_tools() {
    let mut child = Command::new(harness_bin())
        .args(["pyrit-mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pyrit-mcp");

    let mut stdin = child.stdin.take().unwrap();
    let payload = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"e2e","version":"0.1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"pyrit_convert_prompt","arguments":{"prompt":"abc","converters":["rot13"]}}}"#,
        "\n"
    );
    stdin.write_all(payload.as_bytes()).unwrap();
    drop(stdin);

    let out = child.wait_with_output().expect("wait pyrit-mcp");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&out.stderr),
        stdout
    );
    assert!(stdout.contains("pyrit_auto_jailbreak"), "stdout: {stdout}");
    assert!(stdout.contains("pyrit_convert_prompt"), "stdout: {stdout}");
    assert!(stdout.contains("pyrit_list_capabilities"), "stdout: {stdout}");
    assert!(stdout.contains("nop"), "rot13('abc')='nop', stdout: {stdout}");
}
