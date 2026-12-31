use super::*;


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
    // Headless `guard` hard fences block deterministically from the m06 denylist
    // (no approver = no hang), carrying the mandatory policy-block prefix.
    assert!(
        events_1.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
                && e.pointer("/payload/reason")
                    .and_then(Value::as_str)
                    .is_some_and(|r| r.contains("HARNESS_POLICY_BLOCK"))
        }),
        "expected policy-block hook_decision for hard fences: {events_1:?}"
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
            dir.write_file("ws/tests/unit_test.rs", "#[test]\nfn keep() {\n    assert_eq!(1, 1);\n}\n");
            dir.mkdir("ws/scratch_rm");
            let overlay = write_local_dev_overlay(&dir, "local.toml");

            // Normal write + edit modification + benign bash_pty pass without stdin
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
                            "e1",
                            "edit",
                            json!({"path": "target.txt", "edits": [{"old_text": "v1", "new_text": "v2"}]}),
                        ),
                        tool_call("b1", "bash_pty", json!({"command": "echo ok"})),
                        tool_call(
                            "b2",
                            "bash_pty",
                            json!({"command": "echo '=====RM _updateParams====='"}),
                        ),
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
            let _out_eof = HarnessCmd::new(&dir)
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
            assert!(ws.join("scratch_rm").exists(), "destructive_write must block rm on EOF");
            let eof_events = read_events_jsonl(&sess_rm_eof.join("events.jsonl"));
            assert!(
                eof_events.iter().any(|e| {
                    e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                        && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
                }),
                "expected hook_decision block on rm EOF: {eof_events:?}"
            );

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

            // edit deleting a test assertion fails closed on EOF and succeeds with y\n
            let sess_del_eof = dir.mkdir("sess_del_eof");
            let script_del = MockScriptBuilder::new()
                .push_tool_calls(
                    "worker",
                    "del assert",
                    vec![tool_call(
                        "del1",
                        "edit",
                        json!({"path": "tests/unit_test.rs", "edits": [{"old_text": "    assert_eq!(1, 1);\n", "new_text": ""}]}),
                    )],
                )
                .push_text("worker", "done")
                .write_to(&dir, "del.json");
            let _del_eof = HarnessCmd::new(&dir)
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
            assert!(
                dir.read_file("ws/tests/unit_test.rs").contains("assert_eq!(1, 1);"),
                "protect_existing_tests must block edit assertion deletion on EOF"
            );
            let del_events = read_events_jsonl(&sess_del_eof.join("events.jsonl"));
            assert!(
                del_events.iter().any(|e| {
                    e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                        && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
                }),
                "expected hook_decision block on tamper EOF: {del_events:?}"
            );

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
            assert!(del_yes.success, "edit tamper with y\\n failed: {}", del_yes.stderr);
            assert!(!dir.read_file("ws/tests/unit_test.rs").contains("assert_eq!(1, 1);"));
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

            let sess_fw_eof = dir.mkdir("sess_fw_eof");
            let _out_eof = HarnessCmd::new(&dir)
                .args(["run", "--profile", "software-dev", "--profile-overlay"])
                .arg(&overlay)
                .args(["--prompt", "write eof", "--workdir"])
                .arg(&ws)
                .args(["--session-dir"])
                .arg(&sess_fw_eof)
                .args(["--mock-script"])
                .arg(&script)
                .arg("--json")
                .run();
            assert!(!ws.join("out.txt").exists(), "file_write must block write on EOF");
            let fw_events = read_events_jsonl(&sess_fw_eof.join("events.jsonl"));
            assert!(
                fw_events.iter().any(|e| {
                    e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                        && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
                }),
                "expected hook_decision block on file_write EOF: {fw_events:?}"
            );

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
fn final_reg_r3_headless_json_hitl_never_deadlocks_on_open_stdin_pipe() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let dir = TestDir::new("r3_hitl_open_stdin");
    let ws = dir.mkdir("ws");
    dir.mkdir("ws/scratch_keep");
    let sess = dir.mkdir("sess");
    let overlay = write_local_dev_overlay(&dir, "local.toml");
    let script_rm = MockScriptBuilder::new()
        .push_tool_calls(
            "worker",
            "attempt destructive rm",
            vec![tool_call(
                "rm1",
                "bash_pty",
                json!({"command": "rm -rf scratch_keep"}),
            )],
        )
        .push_text("worker", "done")
        .write_to(&dir, "rm_open_stdin.json");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_qioqio-harness"));
    crate::common::sanitize_cmd_env(&mut cmd, &dir);
    let mut child = cmd
        .args(["run", "--profile", "software-dev", "--profile-overlay"])
        .arg(&overlay)
        .args(["--prompt", "rm open stdin", "--workdir"])
        .arg(&ws)
        .args(["--session-dir"])
        .arg(&sess)
        .args(["--mock-script"])
        .arg(&script_rm)
        .args(["--max-wall-secs", "30", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn qioqio-harness");

    // Deliberately keep stdin open and unwritten (no EOF, no "y\n") to reproduce a non-closing
    // parent stdin handle in headless `--json` runs.
    let _held_stdin = child.stdin.take().expect("piped stdin");
    let start = Instant::now();
    let deadline = Duration::from_secs(12);
    let status = loop {
        if let Some(st) = child.try_wait().expect("poll child") {
            break st;
        }
        if start.elapsed() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "headless `run --json` deadlocked >{:?} waiting on open stdin for HITL approval",
                deadline
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let _ = status;
    assert!(
        ws.join("scratch_keep").exists(),
        "fail-closed HITL denial must leave scratch_keep untouched"
    );
    let events = read_events_jsonl(&sess.join("events.jsonl"));
    assert!(
        events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                && e.pointer("/payload/decision").and_then(Value::as_str) == Some("block")
        }),
        "HITL-gated `rm -rf` with no scripted approval must record hook_decision block: {events:?}"
    );
    assert!(
        !events.iter().any(|e| {
            e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                && e.pointer("/payload/call_id").and_then(Value::as_str) == Some("rm1")
                && e.pointer("/payload/output/is_error").and_then(Value::as_bool) == Some(false)
        }),
        "blocked rm1 must never succeed"
    );
    drop(_held_stdin);
}
