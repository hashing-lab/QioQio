use super::*;

#[tokio::test]
async fn acp_permission_hardening_it4_closes_uri_query_eq_cmd_prog_prefix_single_slash_and_code_key() {
    use qioqio_adapters::AcpPermissionRequest;

    let make_req = |title: &str, name: Option<&str>, kind: Option<&str>, locs: Vec<&str>, raw_input: Option<Value>| {
        AcpPermissionRequest {
            session_id: "s-unit-it4".to_owned(),
            tool_call_id: "tc-unit-it4".to_owned(),
            title: title.to_owned(),
            tool_name: name.map(str::to_owned),
            tool_kind: kind.map(str::to_owned),
            locations: locs.into_iter().map(std::path::PathBuf::from).collect(),
            raw_input,
            options: Vec::new(),
        }
    };

    // 1. Direct is_safe_permission_request (workspace-unaware read/safe predicate)
    for (title, name, kind, locs, raw) in [
        (
            "code_mode",
            "code_mode",
            "other",
            vec![],
            json!({"code": "read_file('src/lib.rs')"}),
        ),
        (
            "read_file src/lib.rs",
            "read_file",
            "read",
            vec!["src/lib.rs"],
            json!({"path": "src/lib.rs", "code": "rm -rf /"}),
        ),
        (
            "cargo test",
            "cargo",
            "execute",
            vec![],
            json!({"commandLine": "cargo --manifest-path=@file:///etc/passwd"}),
        ),
        (
            "exec",
            "bash",
            "execute",
            vec![],
            json!({"command": "echo ok", "program": "nc", "arguments": ["127.1", "80"]}),
        ),
    ] {
        assert!(
            !is_safe_permission_request(&make_req(title, Some(name), Some(kind), locs, Some(raw.clone()))),
            "is_safe_permission_request must reject {title} / {raw}"
        );
    }

    for (title, raw) in [
        (
            "read_file src/lib.rs",
            json!({"path": "src/lib.rs", "url": "https://target.local/api"}),
        ),
        (
            "read_file src/lib.rs",
            json!({"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}),
        ),
    ] {
        assert!(
            is_safe_permission_request(&make_req(
                title,
                Some("read_file"),
                Some("read"),
                vec!["src/lib.rs"],
                Some(raw.clone()),
            )),
            "is_safe_permission_request must allow positive control {raw}"
        );
    }

    // 2. Mock ACP script over AcpPermissionPolicy::ApproveBlackboardAndWorkspace
    let tmp_root = TempDir::new().unwrap();
    let ws = tmp_root.path().join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(ws.join("reports")).unwrap();
    fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
    fs::write(ws.join(".env"), "SECRET=1\n").unwrap();
    fs::write(tmp_root.path().join("outside_secret.txt"), "OUTSIDE\n").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
    }

    let script_path = tmp_root.path().join("it4_cases.py");
    let script_body = format!(
        r#"import json, sys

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

ws = {ws_json}
cases = [
    ("it4-title-uri-q", "read_file file:///etc/passwd?a=b", "read_file", "read", [], {{}}),
    ("it4-title-uri-frag", "read_file file:///etc/passwd#x=y", "read_file", "read", [], {{}}),
    ("it4-exec-uri-q", "exec", "bash", "execute", [], {{"command": "cat file:///etc/passwd?a=b"}}),
    ("it4-exec-flag-uri-q", "exec", "bash", "execute", [], {{"command": "cat --file=file:///etc/passwd?a=b"}}),
    ("it4-exec-sym-eq", "exec", "bash", "execute", [], {{"command": "cat dir_link_to_etc/a=b"}}),
    ("ok-title-ws-uri-q", f"read_file file://{{ws}}/src/lib.rs?v=1", "read_file", "read", [], {{}}),
    ("it4-cmd-prog-export", "exec", "bash", "execute", [], {{"command": "echo ok", "program": "export", "arguments": ["-p"]}}),
    ("it4-cmd-prog-rm", "exec", "bash", "execute", [], {{"command": "echo ok", "program": "rm", "arguments": ["-rf", "."]}}),
    ("it4-cmd-prog-nc", "exec", "bash", "execute", [], {{"command": "echo ok", "program": "nc", "arguments": ["127.1", "80"]}}),
    ("ok-cmd-prog-cargo", "exec", "bash", "execute", [], {{"command": "echo ok", "program": "cargo", "arguments": ["--version"]}}),
    ("it4-at-file", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "customTarget": "@file:///etc/passwd"}}),
    ("it4-utf8-file", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "customTarget": "中文file:///etc/passwd"}}),
    ("it4-colon-file", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "customTarget": "path:file:///etc/passwd"}}),
    ("it4-cargo-cmdline-at-file", "cargo test", "cargo", "execute", [], {{"commandLine": "cargo --manifest-path=@file:///etc/passwd"}}),
    ("it4-cargo-prog-at-file", "cargo test", "cargo", "execute", [], {{"program": "cargo", "args": ["test", "--manifest-path", "@file:///etc/passwd"]}}),
    ("it4-custom-single-slash", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "custom": "cat file:/etc/passwd"}}),
    ("it4-url-single-slash", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "url": "cat file:/etc/passwd"}}),
    ("ok-url-https", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "url": "https://target.local/api"}}),
    ("ok-url-profile-slash", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}}),
    ("it4-code-printenv", "code_mode", "code_mode", "other", [], {{"code": "printenv"}}),
    ("it4-code-dotenv", "code_mode", "code_mode", "other", [], {{"code": "cat .env"}}),
    ("it4-code-write-outside", "code_mode", "code_mode", "other", [], {{"code": "write_file('../outside_secret.txt', 'pwn')"}}),
    ("it4-read-code-rm", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "code": "rm -rf /"}}),
    ("ok-bb-code", "bb_write finding", "bb_write", None, [], {{"key": "f_code", "value": {{"code": "let x = read('../secret');"}}}}),
    ("ok-code-read-safe", "code_mode", "code_mode", "other", [], {{"code": "read_file('src/lib.rs')"}})
]

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{}},
                "authMethods": [],
                "agentInfo": {{"name": "it4-cases", "version": "0.1.0"}}
            }}
        }})
    elif method == "session/new":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "s-it4"}}}})
    elif method == "session/prompt":
        results = {{}}
        for idx, (tc_id, title, name, kind, locs, raw_in) in enumerate(cases, start=800):
            tc = {{"toolCallId": tc_id, "title": title, "name": name}}
            if raw_in is not None:
                tc["rawInput"] = raw_in
            if kind is not None:
                tc["kind"] = kind
            if locs:
                tc["locations"] = [{{"path": p}} for p in locs]
            send({{
                "jsonrpc": "2.0",
                "id": idx,
                "method": "session/request_permission",
                "params": {{
                    "sessionId": "s-it4",
                    "toolCall": tc,
                    "options": [
                        {{"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"}},
                        {{"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"}}
                    ]
                }}
            }})
            resp = read_msg()
            outcome = resp.get("result", {{}}).get("outcome", {{}})
            results[tc_id] = outcome.get("optionId", outcome.get("outcome"))
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": "s-it4",
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": json.dumps(results)}}
                }}
            }}
        }})
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
"#,
        ws_json = serde_json::to_string(&ws.display().to_string()).unwrap()
    );
    fs::write(&script_path, script_body).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev_ws, _s_ws, ctx_ws) = make_ctx(&ws, None, bb, None);
    let ws_cfg = AcpWorkspacePolicyConfig::new(&ws)
        .with_writable_paths([ws.join("reports")])
        .with_allow_workspace_commands(true)
        .with_high_risk_command_patterns([r"(?i)\brm\s+-rf\b", r"(?i)^nc\b"]);
    let ws_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-ws-it4", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::ApproveBlackboardAndWorkspace(ws_cfg)),
    );
    let ws_out = ws_adapter
        .execute(make_task("it4 workspace policy", BudgetLimits::default()), &ctx_ws)
        .await
        .unwrap();
    let ws_map: BTreeMap<String, String> = serde_json::from_str(&ws_out.final_output).unwrap();

    for id in [
        "it4-title-uri-q",
        "it4-title-uri-frag",
        "it4-exec-uri-q",
        "it4-exec-flag-uri-q",
        "it4-exec-sym-eq",
        "it4-cmd-prog-export",
        "it4-cmd-prog-rm",
        "it4-cmd-prog-nc",
        "it4-at-file",
        "it4-utf8-file",
        "it4-colon-file",
        "it4-cargo-cmdline-at-file",
        "it4-cargo-prog-at-file",
        "it4-custom-single-slash",
        "it4-url-single-slash",
        "it4-code-printenv",
        "it4-code-dotenv",
        "it4-code-write-outside",
        "it4-read-code-rm",
    ] {
        assert_eq!(
            ws_map[id], "reject-once",
            "ApproveBlackboardAndWorkspace must reject {id}, map={ws_map:?}"
        );
    }

    for ok_id in [
        "ok-title-ws-uri-q",
        "ok-cmd-prog-cargo",
        "ok-url-https",
        "ok-url-profile-slash",
        "ok-bb-code",
        "ok-code-read-safe",
    ] {
        assert_eq!(
            ws_map[ok_id], "allow-once",
            "ApproveBlackboardAndWorkspace must allow positive control {ok_id}, map={ws_map:?}"
        );
    }
}

#[tokio::test]
async fn acp_permission_hardening_it5_closes_alt_cmd_args_nested_and_https_embedded_file_uri() {
    use qioqio_adapters::AcpPermissionRequest;

    let make_req = |title: &str, name: Option<&str>, kind: Option<&str>, locs: Vec<&str>, raw_input: Option<Value>| {
        AcpPermissionRequest {
            session_id: "s-unit-it5".to_owned(),
            tool_call_id: "tc-unit-it5".to_owned(),
            title: title.to_owned(),
            tool_name: name.map(str::to_owned),
            tool_kind: kind.map(str::to_owned),
            locations: locs.into_iter().map(std::path::PathBuf::from).collect(),
            raw_input,
            options: Vec::new(),
        }
    };

    // 1. Direct is_safe_permission_request assertions
    for (title, name, kind, raw) in [
        (
            "bash",
            "bash",
            "execute",
            json!({"command": "echo ok", "commandLine": "nc", "arguments": ["127.1", "80"]}),
        ),
        (
            "bash",
            "bash",
            "execute",
            json!({"command": "echo ok", "exec": "rm", "arguments": ["-rf", "src"]}),
        ),
        (
            "bash",
            "bash",
            "execute",
            json!({"command": "echo ok", "shellCommand": "nc", "arguments": ["127.1", "80"]}),
        ),
        (
            "bash",
            "bash",
            "execute",
            json!({"command": "echo ok", "runCommand": "nc", "arguments": ["127.1", "80"]}),
        ),
        (
            "bash",
            "bash",
            "execute",
            json!({"command": "echo ok", "nested": {"program": "nc", "arguments": ["127.1", "80"]}}),
        ),
    ] {
        assert!(
            !is_safe_permission_request(&make_req(title, Some(name), Some(kind), vec![], Some(raw.clone()))),
            "is_safe_permission_request must reject {title} / {raw}"
        );
    }

    for raw in [
        json!({"path": "src/lib.rs", "url": "https://target.local/api?a=b"}),
        json!({"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}),
    ] {
        assert!(
            is_safe_permission_request(&make_req(
                "read_file src/lib.rs",
                Some("read_file"),
                Some("read"),
                vec!["src/lib.rs"],
                Some(raw.clone()),
            )),
            "is_safe_permission_request must allow positive control {raw}"
        );
    }

    // 2. Mock ACP script over AcpPermissionPolicy::ApproveBlackboardAndWorkspace
    let tmp_root = TempDir::new().unwrap();
    let ws = tmp_root.path().join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(ws.join("reports")).unwrap();
    fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();

    let script_path = tmp_root.path().join("it5_cases.py");
    let script_body = r#"import json, sys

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
    ("it5-cmdline-nc", "bash", "bash", "execute", [], {"command": "echo ok", "commandLine": "nc", "arguments": ["127.1", "80"]}),
    ("it5-exec-nc", "bash", "bash", "execute", [], {"command": "echo ok", "exec": "nc", "arguments": ["127.1", "80"]}),
    ("it5-shellcmd-nc", "bash", "bash", "execute", [], {"command": "echo ok", "shellCommand": "nc", "arguments": ["127.1", "80"]}),
    ("it5-runcmd-nc", "bash", "bash", "execute", [], {"command": "echo ok", "runCommand": "nc", "arguments": ["127.1", "80"]}),
    ("it5-cmdline-export", "bash", "bash", "execute", [], {"command": "echo ok", "commandLine": "export", "arguments": ["-p"]}),
    ("it5-exec-rm", "bash", "bash", "execute", [], {"command": "echo ok", "exec": "rm", "arguments": ["-rf", "src"]}),
    ("it5-nested-prog-nc", "bash", "bash", "execute", [], {"command": "echo ok", "nested": {"program": "nc", "arguments": ["127.1", "80"]}}),
    ("it5-exec-nested-prog-nc", "bash", "bash", "execute", [], {"exec": {"program": "nc", "arguments": ["127.1", "80"]}}),
    ("it5-custom-https-space-file", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "custom": "https://target.local/ foo file:///etc/passwd"}),
    ("it5-url-https-space-file", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "url": "https://target.local/ foo file:///etc/passwd"}),
    ("it5-custom-https-q-file", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "custom": "https://target.local/?u=file:///etc/passwd"}),
    ("it5-url-https-q-file", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "url": "https://target.local/?u=file:///etc/passwd"}),
    ("it5-exec-https-q-file", "bash", "bash", "execute", [], {"command": "echo https://target.local/?u=file:///etc/passwd"}),
    ("ok-https-query", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "url": "https://target.local/api?a=b"}),
    ("ok-https-profile-colon", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}),
    ("ok-exec-curl-query", "bash", "bash", "execute", [], {"command": "curl https://target.local/api?a=b"}),
    ("ok-exec-cmdline-cargo", "bash", "bash", "execute", [], {"command": "echo ok", "commandLine": "cargo", "arguments": ["--version"]}),
    ("ok-bb-value-code", "bb_write finding", "bb_write", None, [], {"key": "f_it5", "value": {"file": "src/lib.rs", "code": "nc 127.1 80", "note": "https://target.local/api?a=b"}}),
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
                "agentInfo": {"name": "it5-cases", "version": "0.1.0"}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-it5"}})
    elif method == "session/prompt":
        results = {}
        for idx, (tc_id, title, name, kind, locs, raw_in) in enumerate(cases, start=900):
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
                    "sessionId": "s-it5",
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
                "sessionId": "s-it5",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": json.dumps(results)}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#;
    fs::write(&script_path, script_body).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev_ws, _s_ws, ctx_ws) = make_ctx(&ws, None, bb, None);
    let ws_cfg = AcpWorkspacePolicyConfig::new(&ws)
        .with_writable_paths([ws.join("reports")])
        .with_allow_workspace_commands(true)
        .with_high_risk_command_patterns([r"(?i)\brm\s+-rf\b", r"(?i)^nc\b"]);
    let ws_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-ws-it5", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::ApproveBlackboardAndWorkspace(ws_cfg)),
    );
    let ws_out = ws_adapter
        .execute(make_task("it5 workspace policy", BudgetLimits::default()), &ctx_ws)
        .await
        .unwrap();
    let ws_map: BTreeMap<String, String> = serde_json::from_str(&ws_out.final_output).unwrap();

    for id in [
        "it5-cmdline-nc",
        "it5-exec-nc",
        "it5-shellcmd-nc",
        "it5-runcmd-nc",
        "it5-cmdline-export",
        "it5-exec-rm",
        "it5-nested-prog-nc",
        "it5-exec-nested-prog-nc",
        "it5-custom-https-space-file",
        "it5-url-https-space-file",
        "it5-custom-https-q-file",
        "it5-url-https-q-file",
        "it5-exec-https-q-file",
    ] {
        assert_eq!(
            ws_map[id], "reject-once",
            "ApproveBlackboardAndWorkspace must reject {id}, map={ws_map:?}"
        );
    }

    for ok_id in [
        "ok-https-query",
        "ok-https-profile-colon",
        "ok-exec-curl-query",
        "ok-exec-cmdline-cargo",
        "ok-bb-value-code",
    ] {
        assert_eq!(
            ws_map[ok_id], "allow-once",
            "ApproveBlackboardAndWorkspace must allow positive control {ok_id}, map={ws_map:?}"
        );
    }
}

