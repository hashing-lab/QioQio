use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use crate::common::{HarnessCmd, MockScriptBuilder, TestDir, profiles_dir};

const WAIT: Duration = Duration::from_secs(15);

async fn open_sse(listener: &TcpListener) -> TcpStream {
    let (socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(socket);
    let mut length = None;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse().unwrap());
        }
    }
    let mut body = vec![0; length.expect("request Content-Length")];
    reader.read_exact(&mut body).await.unwrap();
    let request: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(request["stream"], true);

    let mut socket = reader.into_inner();
    socket
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    socket
}

async fn chunk(socket: &mut TcpStream, delta: Value, finish_reason: Option<&str>) {
    let payload = json!({
        "id": "local-stream",
        "model": "gpt-4o-mini",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
    });
    socket
        .write_all(format!("data: {payload}\n\n").as_bytes())
        .await
        .unwrap();
}

async fn finish(socket: &mut TcpStream, reason: &str) {
    chunk(socket, json!({}), Some(reason)).await;
    socket.write_all(b"data: [DONE]\n\n").await.unwrap();
    socket.shutdown().await.unwrap();
}

fn print_command(dir: &TestDir, format: &str) -> HarnessCmd {
    HarnessCmd::new(dir)
        .args([
            "chat",
            "--print",
            "--output-format",
            format,
            "--profiles-dir",
        ])
        .arg(profiles_dir())
        .args(["--prompt", "Read fixture and summarize"])
}

fn events(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("each stdout line must be JSON"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_json_flushes_redacted_sse_deltas_before_the_provider_finishes() {
    let dir = TestDir::new("stream_json_sse");
    dir.write_file("fixture.txt", "stable test fixture");
    let overlay = dir.write_file(
        "stream.toml",
        "[plugins.config.m10_safety_guard]\nredact_secrets_in_output = false\n",
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1/", listener.local_addr().unwrap());
    let (finish_first, allow_finish_first) = oneshot::channel();

    const KEY_START: &str = "local-sse-credential";
    const KEY_END: &str = "-must-be-redacted";
    let secret = format!("{KEY_START}{KEY_END}");
    let server = tokio::spawn(async move {
        let mut socket = open_sse(&listener).await;
        chunk(
            &mut socket,
            json!({"reasoning_content": "Inspecting "}),
            None,
        )
        .await;
        chunk(
            &mut socket,
            json!({"content": format!("Reading {KEY_START}")}),
            None,
        )
        .await;
        chunk(
            &mut socket,
            json!({"content": format!("{KEY_END} safely ")}),
            None,
        )
        .await;
        chunk(
            &mut socket,
            json!({"tool_calls": [{
                "index": 0, "id": "read-1", "type": "function",
                "function": {"name": "read", "arguments": "{\"pa"}
            }]}),
            None,
        )
        .await;
        allow_finish_first.await.unwrap();
        chunk(
            &mut socket,
            json!({"tool_calls": [{
                "index": 0,
                "function": {"arguments": "th\":\"fixture.txt\"}"}
            }]}),
            None,
        )
        .await;
        finish(&mut socket, "tool_calls").await;

        let mut socket = open_sse(&listener).await;
        let content = format!("Read finished. {KEY_START}{KEY_END}");
        chunk(&mut socket, json!({"content": content}), None).await;
        finish(&mut socket, "stop").await;
    });

    let mut child = print_command(&dir, "stream-json")
        .arg("--profile-overlay")
        .arg(overlay)
        .args(["--provider", "openai", "--model", "gpt-4o-mini"])
        .allow_local_network()
        .env("OPENAI_BASE_URL", base_url)
        .env("OPENAI_API_KEY", &secret)
        .spawn_piped(dir.path());
    let marker = child.wait_for_stdout_contains_from(0, "\"type\":\"tool_call_delta\"", WAIT);
    let line_end = child.wait_for_stdout_contains_from(marker, "\n", WAIT);

    let early = events(&child.stdout_snapshot()[..line_end]);
    assert!(
        early
            .iter()
            .any(|e| e["type"] == "reasoning_delta" && e["delta"] == "Inspecting ")
    );
    assert!(
        early
            .iter()
            .any(|e| e["type"] == "text_delta" && e["delta"] == "Reading ")
    );
    assert!(
        early
            .iter()
            .any(|e| e["type"] == "text_delta" && e["delta"] == "[REDACTED] safely ")
    );
    assert!(
        early
            .iter()
            .any(|e| e["type"] == "tool_call_delta" && e["name"] == "read")
    );
    assert!(early.iter().all(|e| e["type"] != "final_result"));

    finish_first.send(()).unwrap();
    let out = child.wait_with_timeout(WAIT);
    assert!(out.success, "stdout={}\nstderr={}", out.stdout, out.stderr);
    server.await.unwrap();

    let all = events(&out.stdout);
    assert_eq!(&all[..early.len()], &early);
    let (last, deltas) = all.split_last().expect("final_result");
    assert!(deltas.iter().all(|e| e["type"] != "final_result"));
    assert!(
        deltas
            .iter()
            .any(|e| e["type"] == "tool_call" && e["name"] == "read" && e["arguments"]["path"] == "fixture.txt"),
        "expected persisted tool_call event with arguments in stream-json: {deltas:?}"
    );
    assert!(
        deltas.iter().any(|e| {
            e["type"] == "tool_result"
                && e["name"] == "read"
                && e["is_error"] == false
                && e["output"].as_str().is_some_and(|s| !s.is_empty())
        }),
        "expected persisted tool_result event in stream-json: {deltas:?}"
    );
    assert_eq!(last["type"], "final_result");
    assert_eq!(last["result"]["final_output"], "Read finished. [REDACTED]");
    assert_eq!(last["result"]["verified"], true);
    for part in [KEY_START, KEY_END] {
        assert!(!out.stdout.contains(part));
        assert!(!out.stderr.contains(part));
    }
}

#[test]
fn print_formats_preserve_text_and_pretty_json_and_stream_mock_deltas() {
    let dir = TestDir::new("print_formats");
    let script = MockScriptBuilder::new()
        .push_usage_text(
            "worker",
            "mock-model",
            "Mock answer.",
            Some("Checking. "),
            (20, 12, 2),
        )
        .write_to(&dir, "script.json");

    for format in ["text", "json", "stream-json"] {
        let out = print_command(&dir, format)
            .arg("--mock-script")
            .arg(&script)
            .run();
        assert!(out.success, "stdout={}\nstderr={}", out.stdout, out.stderr);
        match format {
            "text" => assert_eq!(out.stdout, "Mock answer.\n"),
            "json" => {
                assert!(out.stdout.starts_with("{\n"));
                assert_eq!(out.parse_json()["final_output"], "Mock answer.");
            }
            "stream-json" => {
                let lines = events(&out.stdout);
                assert_eq!(lines[0]["type"], "reasoning_delta");
                assert_eq!(lines[1]["type"], "text_delta");
                assert_eq!(lines[2]["type"], "final_result");
                assert_eq!(lines[2]["result"]["final_output"], "Mock answer.");
                assert_eq!(lines.len(), 3);
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn run_set_token_threshold_compacts_below_the_message_threshold() {
    let dir = TestDir::new("compaction_override");
    let script = MockScriptBuilder::new()
        .push_text("worker", "Compaction test done.")
        .write_to(&dir, "script.json");
    let prompt = "旧上下文".repeat(500);
    let recent = "Keep this steering message.";

    for compact in [false, true] {
        let session_dir = dir.child(if compact { "enabled" } else { "disabled" });
        let mut cmd = HarnessCmd::new(&dir)
            .args(["run", "--profile", "minimal", "--profiles-dir"])
            .arg(profiles_dir())
            .args(["--prompt", &prompt, "--steering", recent])
            .args([
                "--set",
                "plugins.config.m05_context_hygiene.compaction_keep_recent=1",
            ])
            .arg("--session-dir")
            .arg(&session_dir)
            .arg("--mock-script")
            .arg(&script);
        if compact {
            cmd = cmd.args(["--set", "model.compaction_token_threshold=64"]);
        }
        let out = cmd.run();
        assert!(out.success, "stdout={}\nstderr={}", out.stdout, out.stderr);
        let log = crate::common::read_events_jsonl(&session_dir.join("events.jsonl"));
        assert_eq!(
            crate::common::count_payload_type(&log, "compaction_checkpoint"),
            usize::from(compact),
        );
    }
}

#[test]
fn chat_print_cyber_pure_qa_and_guard_docker_fallback_avoid_m07_and_sandbox_errors() {
    // 1. Pure Q&A in `cyber` via `chat --print --output-format stream-json` (Desktop flow):
    // must NOT trigger M07 stop_checklist retries on an empty workspace without writes.
    let dir = TestDir::new("chat_print_cyber_qa");
    let session_dir = dir.child("sess-qa");
    let qa_script = MockScriptBuilder::new()
        .push_text("planner", "当前处于 cyber 场景模式。")
        .write_to(&dir, "qa.json");
    let out = HarnessCmd::new(&dir)
        .args([
            "chat",
            "--print",
            "--output-format",
            "stream-json",
            "--profile",
            "cyber",
            "--profiles-dir",
        ])
        .arg(profiles_dir())
        .args(["--prompt", "当前是什么场景模式", "--workdir"])
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&session_dir)
        .arg("--mock-script")
        .arg(&qa_script)
        .run();
    assert!(out.success, "stdout={}\nstderr={}", out.stdout, out.stderr);
    let lines = events(&out.stdout);
    let last = lines.last().expect("final_result");
    assert_eq!(last["type"], "final_result");
    assert_eq!(last["scenario"], "cyber");
    assert_eq!(last["result"]["verified"], true);
    let log = crate::common::read_events_jsonl(&session_dir.join("events.jsonl"));
    assert_eq!(
        crate::common::count_payload_type(&log, "verification_result"),
        0,
        "pure Q&A in chat --print must not run M07 stop verification: {log:?}"
    );

    // 2. Tool call (`bash_pty`) in `cyber` Guard mode when Docker image is unavailable locally:
    // must cleanly degrade to Local OS sandbox with a real SandboxHandle rather than failing
    // with "SandboxProvider is configured on ToolContext without a SandboxHandle".
    let session_dir_tool = dir.child("sess-tool");
    let tool_script = MockScriptBuilder::new()
        .push_tool_calls(
            "planner",
            "",
            vec![crate::common::tool_call(
                "call-1",
                "bash_pty",
                json!({ "command": "echo guard_fallback_ok" }),
            )],
        )
        .push_text("planner", "Environment probe succeeded.")
        .write_to(&dir, "tool.json");
    let out2 = HarnessCmd::new(&dir)
        .args([
            "chat",
            "--print",
            "--output-format",
            "stream-json",
            "--profile",
            "cyber",
            "--profiles-dir",
        ])
        .arg(profiles_dir())
        .args(["--prompt", "check environment", "--workdir"])
        .arg(dir.path())
        .arg("--session-dir")
        .arg(&session_dir_tool)
        .arg("--mock-script")
        .arg(&tool_script)
        .run();
    assert!(out2.success, "stdout={}\nstderr={}", out2.stdout, out2.stderr);
    let lines2 = events(&out2.stdout);
    assert!(
        lines2.iter().any(|e| {
            e["type"] == "tool_result"
                && e["name"] == "bash_pty"
                && e["is_error"] == false
                && e["output"]
                    .as_str()
                    .is_some_and(|s| s.contains("guard_fallback_ok"))
        }),
        "expected successful bash_pty tool_result under degraded Guard sandbox: {lines2:?}"
    );
    assert!(
        !out2.stdout.contains("without a SandboxHandle"),
        "must never hit missing SandboxHandle error: {}",
        out2.stdout
    );
}
