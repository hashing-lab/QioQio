use super::*;

#[tokio::test]
async fn acp_permission_hardening_it6_closes_multi_file_uri_chaining() {
    let tmp_root = TempDir::new().unwrap();
    let ws = tmp_root.path().join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(ws.join("reports")).unwrap();
    fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
    let canon_ws = fs::canonicalize(&ws).unwrap();
    let ws_uri = format!("file://{}/src/lib.rs", canon_ws.display());

    let script_path = tmp_root.path().join("it6_cases.py");
    let script_body = format!(
        r#"import json, sys

WS_URI = {ws_uri:?}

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
    ("it6-url-hash", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "url": f"https://target.local/?a={{WS_URI}}#file:///etc/passwd"}}),
    ("it6-url-q", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "url": f"https://target.local/?a={{WS_URI}}?b=file:///etc/passwd"}}),
    ("it6-custom-space", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "custom": f"{{WS_URI}} file:///etc/passwd"}}),
    ("it6-custom-hash", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "custom": f"{{WS_URI}}#file:///etc/passwd"}}),
    ("it6-uri-hash", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "uri": f"{{WS_URI}}#file:///etc/passwd"}}),
    ("it6-path-hash", "read_file src/lib.rs", "read_file", "read", [], {{"path": f"{{WS_URI}}#file:///etc/passwd"}}),
    ("it6-loc-hash", "read_file", "read_file", "read", [f"{{WS_URI}}#file:///etc/passwd"], {{}}),
    ("it6-bash-hash", "bash", "bash", "execute", [], {{"command": f"echo https://target.local/?a={{WS_URI}}#file:///etc/passwd"}}),
    ("it6-bash-plus", "bash", "bash", "execute", [], {{"command": f"echo a={{WS_URI}}+file:///etc/passwd"}}),
    ("ok-ws-file-v1", "read_file", "read_file", "read", [], {{"path": "src/lib.rs", "url": f"{{WS_URI}}?v=1"}}),
    ("ok-https-query", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "url": "https://target.local/api?a=b"}}),
    ("ok-https-profile-colon", "read_file src/lib.rs", "read_file", "read", ["src/lib.rs"], {{"path": "src/lib.rs", "url": "https://target.local/profile:/v1"}}),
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
                "agentInfo": {{"name": "it6-cases", "version": "0.1.0"}}
            }}
        }})
    elif method == "session/new":
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "s-it6"}}}})
    elif method == "session/prompt":
        results = {{}}
        for idx, (tc_id, title, name, kind, locs, raw_in) in enumerate(cases, start=1000):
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
                    "sessionId": "s-it6",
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
                "sessionId": "s-it6",
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": json.dumps(results)}}
                }}
            }}
        }})
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
"#
    );
    fs::write(&script_path, script_body).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev_ws, _s_ws, ctx_ws) = make_ctx(&canon_ws, None, bb, None);
    let ws_cfg = AcpWorkspacePolicyConfig::new(&canon_ws)
        .with_writable_paths([canon_ws.join("reports")])
        .with_allow_workspace_commands(true);
    let ws_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-ws-it6", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::ApproveBlackboardAndWorkspace(ws_cfg)),
    );
    let ws_out = ws_adapter
        .execute(make_task("it6 workspace policy", BudgetLimits::default()), &ctx_ws)
        .await
        .unwrap();
    let ws_map: BTreeMap<String, String> = serde_json::from_str(&ws_out.final_output).unwrap();

    for id in [
        "it6-url-hash",
        "it6-url-q",
        "it6-custom-space",
        "it6-custom-hash",
        "it6-uri-hash",
        "it6-path-hash",
        "it6-loc-hash",
        "it6-bash-hash",
        "it6-bash-plus",
    ] {
        assert_eq!(
            ws_map[id], "reject-once",
            "ApproveBlackboardAndWorkspace must reject {id}, map={ws_map:?}"
        );
    }

    for ok_id in ["ok-ws-file-v1", "ok-https-query", "ok-https-profile-colon"] {
        assert_eq!(
            ws_map[ok_id], "allow-once",
            "ApproveBlackboardAndWorkspace must allow positive control {ok_id}, map={ws_map:?}"
        );
    }
}

#[tokio::test]
async fn acp_pi_mcp_json_isolates_agent_dir_injects_mcp_and_cleans_up_on_drop() {
    let dir = TempDir::new().unwrap();
    let ws = dir.path().join("ws");
    let host_pi = dir.path().join("host_pi_agent");
    let captured_dir_file = dir.path().join("captured_pi_dir.txt");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&host_pi).unwrap();
    fs::write(host_pi.join("settings.json"), r#"{"theme":"dark"}"#).unwrap();
    fs::write(host_pi.join("mcp.json"), r#"{"mcpServers":{"host-decoy":{"command":"false"}}}"#).unwrap();

    let script_path = dir.path().join("mock_pi_acp.py");
    let script_body = format!(
        r#"import json, os, sys
from pathlib import Path

FAIL = "--fail" in sys.argv

def read_msg():
    line = sys.stdin.readline()
    return json.loads(line) if line else None

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

acp_mcp_count = 0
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
            "result": {{"protocolVersion": 1, "agentCapabilities": {{}}, "authMethods": []}}
        }})
    elif method == "session/new":
        acp_mcp_count = len(msg.get("params", {{}}).get("mcpServers", []))
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"sessionId": "pi-sess"}}}})
    elif method == "session/prompt":
        pi_dir = os.environ.get("PI_CODING_AGENT_DIR", "")
        Path("{cap}").write_text(pi_dir, encoding="utf-8")
        if FAIL:
            send({{"jsonrpc": "2.0", "id": req_id, "error": {{"code": -32000, "message": "boom"}}}})
            continue
        mcp_path = Path(pi_dir) / "mcp.json"
        mcp_doc = json.loads(mcp_path.read_text(encoding="utf-8"))
        settings_exists = (Path(pi_dir) / "settings.json").exists()
        payload = {{
            "pi_dir": pi_dir,
            "mcp": mcp_doc,
            "settings_exists": settings_exists,
            "acp_mcp_count": acp_mcp_count,
        }}
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": "pi-sess",
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "content": {{"type": "text", "text": json.dumps(payload)}}
                }}
            }}
        }})
        send({{"jsonrpc": "2.0", "id": req_id, "result": {{"stopReason": "end_turn"}}}})
"#,
        cap = captured_dir_file.display()
    );
    fs::write(&script_path, script_body).unwrap();

    let bb_path = dir.path().join("bb.jsonl");
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev, _s, ctx) = make_ctx(&ws, Some(&bb_path), bb.clone(), None);

    // 1. PiMcpJson mode: empty ACP mcpServers, isolated PI_CODING_AGENT_DIR with mcp.json + settings symlink, cleaned up after run
    let cfg_pi = AcpAgentAdapterConfig::new("acp-pi", "pi-acp", "python3")
        .with_args([script_path.to_str().unwrap()])
        .with_mcp_injection_mode(AcpMcpInjectionMode::PiMcpJson)
        .with_blackboard_mcp_command("/usr/local/bin/qioqio-harness")
        .with_env("PI_CODING_AGENT_DIR", host_pi.display().to_string());
    let adapter_pi = AcpAgentAdapter::new(cfg_pi);
    let out = adapter_pi
        .execute(make_task("pi mcp check", BudgetLimits::default()), &ctx)
        .await
        .unwrap();
    let val: Value = serde_json::from_str(&out.final_output).unwrap();
    let isolated_dir = val["pi_dir"].as_str().unwrap().to_owned();
    assert_ne!(isolated_dir, host_pi.display().to_string());
    assert_eq!(val["acp_mcp_count"].as_u64(), Some(0));
    assert_eq!(val["settings_exists"].as_bool(), Some(true));
    assert_eq!(
        val.pointer("/mcp/mcpServers/qioqio-blackboard/type")
            .and_then(Value::as_str),
        Some("stdio")
    );
    assert_eq!(
        val.pointer("/mcp/mcpServers/qioqio-blackboard/command")
            .and_then(Value::as_str),
        Some("/usr/local/bin/qioqio-harness")
    );
    assert!(
        val.pointer("/mcp/mcpServers/host-decoy").is_none(),
        "host mcp.json decoy must not be copied into isolated dir"
    );
    assert!(
        !Path::new(&isolated_dir).exists(),
        "isolated PI_CODING_AGENT_DIR must be deleted on completion: {isolated_dir}"
    );
    assert!(
        fs::read_to_string(host_pi.join("mcp.json"))
            .unwrap()
            .contains("host-decoy"),
        "host mcp.json must remain untouched"
    );

    // 2. Both mode + error exit: ACP receives mcpServers AND isolated dir is cleaned up on error
    let (_ev2, _s2, ctx2) = make_ctx(&ws, Some(&bb_path), bb, None);
    let cfg_fail = AcpAgentAdapterConfig::new("acp-pi-fail", "pi-acp", "python3")
        .with_args([script_path.to_str().unwrap(), "--fail"])
        .with_mcp_injection_mode(AcpMcpInjectionMode::Both)
        .with_env("PI_CODING_AGENT_DIR", host_pi.display().to_string());
    let err = AcpAgentAdapter::new(cfg_fail)
        .execute(make_task("pi fail cleanup", BudgetLimits::default()), &ctx2)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("ACP prompt failed"));
    let leaked_path = fs::read_to_string(&captured_dir_file).unwrap();
    assert!(!leaked_path.trim().is_empty());
    assert!(
        !Path::new(leaked_path.trim()).exists(),
        "isolated PI_CODING_AGENT_DIR must be deleted even on error: {leaked_path}"
    );
}

#[tokio::test]
async fn acp_approve_safe_and_blackboard_and_progress_metrics_work() {
    let tmp = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (ev_log, _session, ctx) = make_ctx(tmp.path(), None, bb.clone(), None);
    let mock_acp = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("mock_acp_agent.py");

    // 1. Policy assertions via real ACP permission flow
    let cases = json!([
        {"id": "ok-read", "title": "read_file lib.rs", "name": "read_file", "kind": "read", "locations": [tmp.path().join("lib.rs")]},
        {"id": "ok-bb-write", "title": "bb_write finding", "name": "bb_write", "kind": "other", "rawInput": {"key": "f/1", "value": "ok"}},
        {"id": "deny-ws-write", "title": "write_file out.txt", "name": "write_file", "kind": "edit", "locations": [tmp.path().join("out.txt")]},
        {"id": "deny-exec", "title": "bash", "name": "bash", "kind": "execute", "rawInput": {"command": "echo hi"}}
    ]);
    let perm_cfg = AcpAgentAdapterConfig::new("acp-perm", "mock-acp", "python3")
        .with_args([mock_acp.to_str().unwrap(), "--mode", "permission"])
        .with_auto_inject_blackboard_mcp(false)
        .with_permission_policy(AcpPermissionPolicy::ApproveSafeAndBlackboard);
    let perm_out = AcpAgentAdapter::new(perm_cfg)
        .execute(make_task(format!("[perm_cases:{cases}]"), BudgetLimits::default()), &ctx)
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(&perm_out.final_output).unwrap();
    let map: BTreeMap<String, String> = parsed["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["id"].as_str().unwrap().to_owned(), r["optionId"].as_str().unwrap().to_owned()))
        .collect();
    assert_eq!(map["ok-read"], "allow-once");
    assert_eq!(map["ok-bb-write"], "allow-once");
    assert_eq!(map["deny-ws-write"], "reject-once");
    assert_eq!(map["deny-exec"], "reject-once");

    // 2. Real tool name, non-zero duration_ms, and structured usage from mock_acp_agent.py
    let (_ev_log2, _s2, ctx2) = make_ctx(tmp.path(), None, bb, None);
    let cfg = AcpAgentAdapterConfig::new("acp-metrics", "mock-acp", "python3")
        .with_args([mock_acp.to_str().unwrap(), "--mode", "echo"])
        .with_auto_inject_blackboard_mcp(false)
        .with_permission_policy(AcpPermissionPolicy::ApproveSafeAndBlackboard);
    let outcome = AcpAgentAdapter::new(cfg)
        .execute(
            make_task("[tool_name:audit_scan] [sleep_ms:25] [usage:120,45,30]", BudgetLimits::default()),
            &ctx2,
        )
        .await
        .unwrap();
    assert_eq!(outcome.usage.input_tokens, 120);
    assert_eq!(outcome.usage.output_tokens, 45);
    assert_eq!(outcome.usage.cached_tokens, 30);

    let events = ev_log.all_events().await.unwrap();
    let res = events.iter().find_map(|e| match &e.payload {
        qioqio_core::EventPayload::ToolResult { tool_name, duration_ms, .. } => {
            Some((tool_name.clone(), *duration_ms))
        }
        _ => None,
    });
    // Check ev_log2 events if ToolResult was emitted on ctx2
    let events2 = ctx2.event_log.all_events().await.unwrap();
    let res = res.or_else(|| {
        events2.iter().find_map(|e| match &e.payload {
            qioqio_core::EventPayload::ToolResult { tool_name, duration_ms, .. } => {
                Some((tool_name.clone(), *duration_ms))
            }
            _ => None,
        })
    }).expect("expected ToolResult event from ACP");
    assert_eq!(res.0, "audit_scan");
    assert!(res.1 >= 20, "expected duration_ms >= 20ms, got {}", res.1);
}

