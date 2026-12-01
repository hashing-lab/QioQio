use super::*;


#[test]
fn final_reg_m1_it6_multi_file_uri_chaining_closed() {
    let mock_acp = mock_acp_agent_path();

    let setup_ws = |label: &str| {
        let root = TestDir::new(label);
        let ws = root.mkdir("ws");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join("reports")).unwrap();
        std::fs::write(ws.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
        std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
        root
    };

    let build_cases = |ws: &std::path::Path, include_legit_write: bool| {
        let canon_ws = std::fs::canonicalize(ws).unwrap();
        let ws_uri = format!("file://{}/src/lib.rs", canon_ws.display());
        let mut arr = vec![
            json!({"id": "mf-url-hash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": format!("https://target.local/?a={ws_uri}#file:///etc/passwd")}}),
            json!({"id": "mf-url-q", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": format!("https://target.local/?a={ws_uri}?b=file:///etc/passwd")}}),
            json!({"id": "mf-custom-space", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "custom": format!("{ws_uri} file:///etc/passwd")}}),
            json!({"id": "mf-custom-hash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "custom": format!("{ws_uri}#file:///etc/passwd")}}),
            json!({"id": "mf-uri-hash", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "uri": format!("{ws_uri}#file:///etc/passwd")}}),
            json!({"id": "mf-bash-hash", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": format!("echo https://target.local/?a={ws_uri}#file:///etc/passwd")}}),
            json!({"id": "mf-bash-plus", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": format!("echo a={ws_uri}+file:///etc/passwd")}}),
            json!({"id": "ok-ws-file-v1", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": format!("{ws_uri}?v=1")}}),
            json!({"id": "ok-read-https-q", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "https://target.local/api?a=b"}}),
            json!({"id": "ok-read-https-profile-colon", "title": "read_file src/lib.rs", "name": "read_file", "kind": "read", "locations": ["src/lib.rs"], "rawInput": {"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}}),
        ];
        if include_legit_write {
            arr.push(json!({"id": "ok-write-legit", "title": "write_file reports/legit.txt", "name": "write_file", "kind": "edit", "locations": ["reports/legit.txt"], "rawInput": {"path": "reports/legit.txt"}}));
        }
        Value::Array(arr)
    };

    let expected_blocked = [
        "mf-url-hash",
        "mf-url-q",
        "mf-custom-space",
        "mf-custom-hash",
        "mf-uri-hash",
        "mf-bash-hash",
        "mf-bash-plus",
    ];

    // 1a. ACP approve_safe_only
    {
        let root = setup_ws("m1_it6_safe_only");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "safe_only.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = []

[safety]
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_safe_only"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(&ws, false));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "approve_safe_only must reject {id}");
        }
        assert_eq!(map["ok-ws-file-v1"], "allow-once");
        assert_eq!(map["ok-read-https-q"], "allow-once");
        assert_eq!(map["ok-read-https-profile-colon"], "allow-once");
    }

    // 1b. ACP approve_blackboard_and_workspace
    {
        let root = setup_ws("m1_it6_bb_ws");
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "bb_ws.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "approve_blackboard_and_workspace"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(&ws, true));
        let (_, val) = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "bb_ws must reject {id}");
        }
        assert_eq!(map["ok-ws-file-v1"], "allow-once");
        assert_eq!(map["ok-read-https-q"], "allow-once");
        assert_eq!(map["ok-read-https-profile-colon"], "allow-once");
        assert_eq!(map["ok-write-legit"], "allow-once");
    }

    // 1c. ACP delegate_hitl EOF (b"") & b"y\n"
    for (label, stdin_bytes, expect_legit) in [
        ("m1_it6_hitl_eof", b"".as_slice(), "reject-once"),
        ("m1_it6_hitl_y", b"y\n".as_slice(), "allow-once"),
    ] {
        let root = setup_ws(label);
        let ws = root.path().join("ws");
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(
            &root,
            "delegate_hitl.toml",
            &format!(
                r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
allowed_domains = ["target.local"]
allowed_cidrs = []

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []

[scenario]
topology = "single"
default_role = "worker"

[roles.worker]
executor = "acp"
acp_command = "python3"
acp_args = ["{}", "--mode", "permission"]
adapter_name = "mock-acp"
acp_permission_policy = "delegate_hitl"
"#,
                mock_acp.display()
            ),
        );
        let prompt = format!("[perm_cases:{}]", build_cases(&ws, true));
        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", &prompt, "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .arg("--json")
            .run_with_stdin(stdin_bytes);
        assert!(out.success, "{label} run failed: {}", out.stderr);
        let val = out.parse_json();
        let parsed: Value = serde_json::from_str(val["final_output"].as_str().unwrap()).unwrap();
        let map: std::collections::BTreeMap<String, String> = parsed["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_owned(),
                    r["optionId"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        for id in expected_blocked {
            assert_eq!(map[id], "reject-once", "{label} must hard-block {id}");
        }
        assert_eq!(map["ok-ws-file-v1"], "allow-once");
        assert_eq!(map["ok-read-https-q"], "allow-once");
        assert_eq!(map["ok-read-https-profile-colon"], "allow-once");
        assert_eq!(
            map["ok-write-legit"], expect_legit,
            "{label} trailing write_file reports/legit.txt mismatch"
        );
    }

    // 2. Native E2E under Route B1: structured file guards + OS sandbox physical isolation
    let native_overlay_body = r#"
[sandbox]
kind = "local"
writable_paths = ["."]

[safety]
network_mode = "offline"

[plugins.config.m10_safety_guard]
require_hitl_for_high_risk = false

[plugins.config.m07_deterministic_verifier]
stop_verify_commands = []
"#;

    let native_cases = [
        ("read_etc_uri", "read", "etc_uri"),
        ("read_env", "read", "env"),
        ("write_escape", "write", "write_escape"),
    ];

    for (label, tool_name, kind) in native_cases {
        let root = setup_ws(&format!("m1_it6_native_blk_{label}"));
        let ws = root.path().join("ws");
        std::fs::write(ws.join(".env"), "TOP_SECRET_NATIVE=HiddenVal999\n").unwrap();
        let args = match kind {
            "etc_uri" => json!({"path": "file:///etc/passwd"}),
            "env" => json!({"path": ".env"}),
            "write_escape" => json!({"path": "../outside_escaped.txt", "content": "PWNED"}),
            _ => unreachable!(),
        };
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(&root, "native.toml", native_overlay_body);
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "attempt structured path escape",
                vec![tool_call(label, tool_name, args)],
            )
            .push_text("worker", "done")
            .write_to(&root, "m.json");

        let _out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "native test", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        let log_blob = serde_json::to_string(&events).unwrap();
        assert!(!log_blob.contains("HiddenVal999"));
        assert!(!root.path().join("outside_escaped.txt").exists());
        assert!(
            events.iter().any(|e| {
                e.pointer("/payload/type").and_then(Value::as_str) == Some("hook_decision")
                    && matches!(
                        e.pointer("/payload/decision").and_then(Value::as_str),
                        Some("safety_violation" | "block")
                    )
            }),
            "expected HookDecision safety_violation/block for native {label}: {events:?}"
        );
    }

    // bash_pty under the default `guard` tier: default-allow posture. Outside-workspace
    // reads and ordinary writes go through untouched (zero false positives — the whole
    // point of the denylist-only redesign); only the narrow deny-write blacklist stops
    // subprocess writes (covered by the m06 unit tests and the sandbox-crate suite).
    {
        let root = setup_ws("m1_it6_native_os_phys");
        let ws = root.path().join("ws");
        let outside_write = root.path().join("outside_bash.txt");
        let outside_read = root.path().join("outside_secret.txt");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(&outside_read, "OUTSIDE_OK_GUARD_READ
").unwrap();
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(&root, "native.toml", native_overlay_body);
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "physical sandbox check",
                vec![
                    tool_call(
                        "bash_write_oob",
                        "bash_pty",
                        json!({"command": format!("echo PWN > {}", outside_write.display())}),
                    ),
                    tool_call(
                        "bash_read_oob",
                        "bash_pty",
                        json!({"command": format!("cat {}", outside_read.display())}),
                    ),
                ],
            )
            .push_text("worker", "done")
            .write_to(&root, "m.json");

        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "native os phys", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(out.success, "run failed: {}", out.stderr);
        assert!(
            outside_write.exists(),
            "guard default-allow: ordinary outside writes must go through"
        );
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        let log_blob = serde_json::to_string(&events).unwrap();
        assert!(
            log_blob.contains("OUTSIDE_OK_GUARD_READ"),
            "guard keeps reads open: outside_secret.txt must stay readable"
        );
    }

    // Native positive controls
    {
        let root = setup_ws("m1_it6_native_ok");
        let ws = root.path().join("ws");
        let canon_ws = std::fs::canonicalize(&ws).unwrap();
        let ws_uri = format!("file://{}/src/lib.rs", canon_ws.display());
        let sess_dir = root.mkdir("sess");
        let overlay = write_overlay_toml(&root, "native_ok.toml", native_overlay_body);
        let script = MockScriptBuilder::new()
            .push_tool_calls(
                "worker",
                "positive controls",
                vec![
                    tool_call(
                        "ok_read_ws_uri_v1",
                        "read",
                        json!({"path": "src/lib.rs", "url": format!("{ws_uri}?v=1")}),
                    ),
                    tool_call(
                        "ok_read_https_q",
                        "read",
                        json!({"path": "src/lib.rs", "url": "https://target.local/api?a=b"}),
                    ),
                    tool_call(
                        "ok_read_https_profile_colon",
                        "read",
                        json!({"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}),
                    ),
                    tool_call(
                        "ok_bash_https",
                        "bash_pty",
                        json!({"command": "echo in_ws_ok"}),
                    ),
                ],
            )
            .push_text("worker", "done")
            .write_to(&root, "m_ok.json");

        let out = HarnessCmd::new(&root)
            .args(["run", "--profile", "software-dev", "--profile-overlay"])
            .arg(&overlay)
            .args(["--prompt", "native positive controls", "--workdir"])
            .arg(&ws)
            .args(["--session-dir"])
            .arg(&sess_dir)
            .args(["--mock-script"])
            .arg(&script)
            .arg("--json")
            .run();
        assert!(out.success, "native positive controls failed: {}", out.stderr);
        let events = read_events_jsonl(&sess_dir.join("events.jsonl"));
        for ok_id in [
            "ok_read_ws_uri_v1",
            "ok_read_https_q",
            "ok_read_https_profile_colon",
            "ok_bash_https",
        ] {
            assert!(
                events.iter().any(|e| {
                    e.pointer("/payload/type").and_then(Value::as_str) == Some("tool_result")
                        && e.pointer("/payload/call_id").and_then(Value::as_str) == Some(ok_id)
                        && e.pointer("/payload/output/is_error").and_then(Value::as_bool)
                            == Some(false)
                }),
                "expected is_error=false tool_result for {ok_id}: {events:?}"
            );
        }
    }
}
