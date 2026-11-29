use super::*;

#[tokio::test]
async fn native_executor_runs_tools_and_supports_cancellation() {
    let tmp = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (event_log, session, ctx) = make_ctx(tmp.path(), None, bb.clone(), None);

    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(EchoTool)).unwrap();
    let registry = Arc::new(RwLock::new(reg));
    let plugins = Arc::new(PluginManager::new(2));
    let llm = Arc::new(MockLlm {
        calls: AtomicUsize::new(0),
        delay_ms: 0,
    });

    let executor = NativeExecutor::new("native-1", llm, plugins.clone(), registry.clone());
    assert_eq!(executor.id(), "native-1");
    assert_eq!(executor.kind(), ExecutorKind::Native);
    assert_eq!(executor.capabilities().declared_tools, vec!["echo_tool"]);

    let outcome = executor
        .execute(make_task("please echo", BudgetLimits::default()), &ctx)
        .await
        .unwrap();

    assert!(outcome.verified);
    assert_eq!(outcome.termination, RunTermination::Completed);
    assert_eq!(outcome.final_output, "done: echoed hello");
    assert_eq!(session.status().await, SessionStatus::Completed);

    let events = event_log.all_events().await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ToolResult { tool_name, output, .. }
            if tool_name == "echo_tool" && output.content == "echo:hello"
    )));

    // Now test cancellation via NativeExecutor::cancel(&task_id) while LLM is delayed
    let (_ev2, session2, ctx2) = make_ctx(tmp.path(), None, bb.clone(), None);
    let slow_llm = Arc::new(MockLlm {
        calls: AtomicUsize::new(0),
        delay_ms: 5000,
    });
    let cancel_exec = Arc::new(NativeExecutor::with_dispatcher(
        NativeExecutorConfig::new("native-slow"),
        slow_llm,
        plugins,
        registry,
        None,
    ));
    let cancel_task = make_task("slow task", BudgetLimits::default());
    let cancel_task_id = cancel_task.task_id.clone();

    let exec_clone = Arc::clone(&cancel_exec);
    let handle = tokio::spawn(async move { exec_clone.execute(cancel_task, &ctx2).await });

    tokio::time::sleep(Duration::from_millis(50)).await;
    cancel_exec.cancel(&cancel_task_id).await.unwrap();
    let err = handle.await.unwrap().unwrap_err();
    assert!(matches!(err, CoreError::Cancelled));
    assert_eq!(session2.status().await, SessionStatus::Cancelled);

    // Pre-cancelled context immediately fails closed with CoreError::Cancelled
    let (tx, rx) = watch::channel(true);
    let (_ev3, _s3, ctx3) = make_ctx(tmp.path(), None, bb, Some(rx));
    let err3 = cancel_exec
        .execute(make_task("never runs", BudgetLimits::default()), &ctx3)
        .await
        .unwrap_err();
    drop(tx);
    assert!(matches!(err3, CoreError::Cancelled));
}

#[tokio::test]
async fn blackboard_mcp_server_and_client_duplex_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_event_log, session, _ctx) = make_ctx(tmp.path(), None, bb.clone(), None);

    let server = BlackboardMcpServer::new(bb.clone(), AgentId::from_string("mcp-default"))
        .with_session(session.clone());
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);

    let ct = CancellationToken::new();
    let server_ct = ct.clone();
    let server_handle = tokio::spawn(async move { server.serve_stream(server_io, server_ct).await });

    let manager = McpClientManager::new();
    let mut registry = ToolRegistry::new();
    let registered = manager
        .register_stream_into(
            "bb",
            client_io,
            None,
            false,
            vec!["blackboard".to_owned()],
            &mut registry,
        )
        .await
        .unwrap();

    let registered_set: BTreeSet<String> = registered.into_iter().collect();
    assert_eq!(
        registered_set,
        BTreeSet::from([
            "bb_read".to_owned(),
            "bb_write".to_owned(),
            "bb_claim_intent".to_owned(),
            "bb_release_intent".to_owned(),
            "bb_list".to_owned(),
        ])
    );

    // Verify canonical schema ordering
    let write_spec = registry.get("bb_write").unwrap().spec();
    let schema_json = write_spec.canonical_schema_json();
    assert!(!schema_json.is_empty());

    let tool_ctx = ToolContext::new(
        SessionId::from_string("sess-1"),
        AgentId::from_string("agent-a"),
        tmp.path().to_path_buf(),
    );

    // 1. bb_write
    let write_tool = registry.get("bb_write").unwrap();
    let write_out = write_tool
        .execute(
            json!({
                "key": "findings/sqli",
                "layer": "working",
                "kind": "finding",
                "value": { "severity": "high", "file": "auth.rs" },
                "author": "agent-a"
            }),
            &tool_ctx,
        )
        .await
        .unwrap();
    assert!(!write_out.is_error);
    let write_val: Value = serde_json::from_str(&write_out.content).unwrap();
    assert_eq!(write_val["version"], 1);

    // 2. bb_read (found + missing)
    let read_tool = registry.get("bb_read").unwrap();
    let read_out = read_tool
        .execute(json!({ "key": "findings/sqli" }), &tool_ctx)
        .await
        .unwrap();
    let read_val: Value = serde_json::from_str(&read_out.content).unwrap();
    assert_eq!(read_val["found"], true);
    assert_eq!(read_val["entry"]["value"]["severity"], "high");

    let miss_out = read_tool
        .execute(json!({ "key": "findings/none" }), &tool_ctx)
        .await
        .unwrap();
    let miss_val: Value = serde_json::from_str(&miss_out.content).unwrap();
    assert_eq!(miss_val["found"], false);

    // 3. bb_claim_intent + contention + release
    let claim_tool = registry.get("bb_claim_intent").unwrap();
    let claim_a = claim_tool
        .execute(
            json!({
                "key": "file:src/lib.rs",
                "owner": "agent-a",
                "lease_secs": 120,
                "note": "editing module"
            }),
            &tool_ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&claim_a.content).unwrap()["claimed"],
        true
    );

    let claim_b = claim_tool
        .execute(
            json!({
                "key": "file:src/lib.rs",
                "owner": "agent-b",
                "lease_secs": 120
            }),
            &tool_ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&claim_b.content).unwrap()["claimed"],
        false
    );

    let release_tool = registry.get("bb_release_intent").unwrap();
    let rel_b = release_tool
        .execute(
            json!({ "key": "file:src/lib.rs", "owner": "agent-b" }),
            &tool_ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&rel_b.content).unwrap()["released"],
        false
    );

    // 4. bb_list with include_intents: true
    let list_tool = registry.get("bb_list").unwrap();
    let list_out = list_tool
        .execute(
            json!({
                "layer": "working",
                "prefix": "findings/",
                "include_intents": true
            }),
            &tool_ctx,
        )
        .await
        .unwrap();
    let list_val: Value = serde_json::from_str(&list_out.content).unwrap();
    assert_eq!(list_val["entries"].as_array().unwrap().len(), 1);
    assert_eq!(list_val["intents"].as_array().unwrap().len(), 1);

    let rel_a = release_tool
        .execute(
            json!({ "key": "file:src/lib.rs", "owner": "agent-a" }),
            &tool_ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&rel_a.content).unwrap()["released"],
        true
    );

    let claim_b2 = claim_tool
        .execute(
            json!({ "key": "file:src/lib.rs", "owner": "agent-b", "lease_secs": 60 }),
            &tool_ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&claim_b2.content).unwrap()["claimed"],
        true
    );

    // Verify BlackboardStore directly reflects the MCP write
    let direct: Option<BlackboardEntry> = bb.read("findings/sqli").await.unwrap();
    assert!(direct.is_some());
    assert_eq!(direct.unwrap().layer, BlackboardLayer::Working);
    assert_eq!(bb.list_intents().await.unwrap().len(), 1);

    manager.shutdown_all().await.unwrap();
    ct.cancel();
    server_handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn blackboard_mcp_default_lease_secs_is_120_and_builder_overrides() {
    // 1. Default BlackboardMcpServer::new uses 120s when lease_secs is omitted
    {
        let bb = Arc::new(InMemoryBlackboardStore::new());
        let server = BlackboardMcpServer::new(bb.clone(), AgentId::from_string("mcp-default"));
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let ct = CancellationToken::new();
        let server_ct = ct.clone();
        let server_handle =
            tokio::spawn(async move { server.serve_stream(server_io, server_ct).await });

        let manager = McpClientManager::new();
        let mut registry = ToolRegistry::new();
        manager
            .register_stream_into("bb", client_io, None, false, vec![], &mut registry)
            .await
            .unwrap();

        let tool_ctx = ToolContext::new(
            SessionId::from_string("sess-default-lease"),
            AgentId::from_string("agent-a"),
            std::path::PathBuf::from("."),
        );
        let claim_tool = registry.get("bb_claim_intent").unwrap();
        let out = claim_tool
            .execute(json!({ "key": "intent/default" }), &tool_ctx)
            .await
            .unwrap();
        let val: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(val["claimed"], true);
        assert_eq!(val["lease_secs"], 120);

        let intents = bb.list_intents().await.unwrap();
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].lease_secs, 120);

        manager.shutdown_all().await.unwrap();
        ct.cancel();
        server_handle.await.unwrap().unwrap();
    }

    // 2. with_default_lease_secs(45) overrides omitted lease_secs to 45s
    {
        let bb = Arc::new(InMemoryBlackboardStore::new());
        let server = BlackboardMcpServer::new(bb.clone(), AgentId::from_string("mcp-custom"))
            .with_default_lease_secs(45);
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let ct = CancellationToken::new();
        let server_ct = ct.clone();
        let server_handle =
            tokio::spawn(async move { server.serve_stream(server_io, server_ct).await });

        let manager = McpClientManager::new();
        let mut registry = ToolRegistry::new();
        manager
            .register_stream_into("bb", client_io, None, false, vec![], &mut registry)
            .await
            .unwrap();

        let tool_ctx = ToolContext::new(
            SessionId::from_string("sess-custom-lease"),
            AgentId::from_string("agent-b"),
            std::path::PathBuf::from("."),
        );
        let claim_tool = registry.get("bb_claim_intent").unwrap();
        let out = claim_tool
            .execute(json!({ "key": "intent/custom" }), &tool_ctx)
            .await
            .unwrap();
        let val: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(val["claimed"], true);
        assert_eq!(val["lease_secs"], 45);

        let intents = bb.list_intents().await.unwrap();
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].lease_secs, 45);

        manager.shutdown_all().await.unwrap();
        ct.cancel();
        server_handle.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn mcp_client_child_process_stdio_discovery_and_execution() {
    let tmp = TempDir::new().unwrap();
    let script_path = tmp.path().join("mock_mcp_server.py");
    let script = r#"import json, sys

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-03-26",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mock-py-mcp", "version": "0.1.0"}
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": [
                    {
                        "name": "ro_inspect",
                        "description": "Read-only inspector",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "target": {"type": "string"},
                                "depth": {"type": "integer"}
                            },
                            "required": ["target"]
                        },
                        "annotations": {"readOnlyHint": True}
                    },
                    {
                        "name": "fail_tool",
                        "description": "Returns tool error",
                        "inputSchema": {"type": "object", "properties": {}}
                    },
                    {
                        "name": "slow_tool",
                        "description": "Sleeps before responding",
                        "inputSchema": {"type": "object", "properties": {}}
                    }
                ]
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        params = msg.get("params", {})
        name = params.get("name")
        args = params.get("arguments", {})
        if name == "ro_inspect":
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": f"inspected:{args.get('target')}"}],
                    "isError": False
                }
            }
        elif name == "slow_tool":
            import time
            time.sleep(2.0)
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": "finished slow"}],
                    "isError": False
                }
            }
        else:
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": "tool exploded"}],
                    "isError": True
                }
            }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;
    fs::write(&script_path, script).unwrap();

    let manager = McpClientManager::new();
    let mut registry = ToolRegistry::new();
    let cfg = McpServerConfig::new("py-mcp", "python3")
        .with_args([script_path.to_str().unwrap()])
        .with_cwd(tmp.path())
        .with_tool_prefix("ext__")
        .with_deferred_tools(true);

    let names = manager.register_into(cfg, &mut registry).await.unwrap();
    assert_eq!(names.len(), 3);
    assert!(registry.get("ext__ro_inspect").is_some());
    assert!(registry.get("ext__fail_tool").is_some());
    assert!(registry.get("ext__slow_tool").is_some());

    let ro_tool = registry.get("ext__ro_inspect").unwrap();
    assert!(ro_tool.is_concurrency_safe());
    assert!(ro_tool.spec().deferred);
    assert!(ro_tool.spec().read_only);

    let tool_ctx = ToolContext::new(
        SessionId::from_string("s1"),
        AgentId::from_string("a1"),
        tmp.path().to_path_buf(),
    );
    let out = ro_tool
        .execute(json!({ "target": "src/main.rs" }), &tool_ctx)
        .await
        .unwrap();
    assert!(!out.is_error);
    assert_eq!(out.content, "inspected:src/main.rs");

    let fail_tool = registry.get("ext__fail_tool").unwrap();
    assert!(!fail_tool.is_concurrency_safe());
    let fail_out = fail_tool.execute(json!({}), &tool_ctx).await.unwrap();
    assert!(fail_out.is_error);
    assert_eq!(fail_out.content, "tool exploded");

    // Cancellation mid-call returns CoreError::Cancelled
    let slow_tool = registry.get("ext__slow_tool").unwrap();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let cancel_ctx = tool_ctx.clone().with_cancel(cancel_rx);
    let slow_handle = tokio::spawn(async move { slow_tool.execute(json!({}), &cancel_ctx).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = cancel_tx.send(true);
    let cancel_err = slow_handle.await.unwrap().unwrap_err();
    assert!(matches!(cancel_err, CoreError::Cancelled));

    assert!(manager.disconnect("py-mcp").await.unwrap());
    assert!(!manager.disconnect("py-mcp").await.unwrap());
}

#[tokio::test]
async fn generic_cli_adapter_streams_env_cwd_timeout_and_cancel() {
    let tmp = TempDir::new().unwrap();
    let bb_path = tmp.path().join("bb.jsonl");
    let script_path = tmp.path().join("mock_cli.py");
    let script = r#"import os, sys, time

prompt = sys.stdin.read().strip()
if prompt == "SLEEP":
    time.sleep(10)
    sys.exit(0)
if prompt == "FAIL":
    sys.stderr.write("cli fatal error\n")
    sys.stderr.flush()
    sys.exit(7)

sys.stderr.write("cli debug stderr\n")
sys.stderr.flush()
print(f"cwd={os.getcwd()}")
print(f"sid={os.environ.get('QIOQIO_SESSION_ID')}")
print(f"aid={os.environ.get('QIOQIO_AGENT_ID')}")
print(f"bb={os.environ.get('QIOQIO_BLACKBOARD_PATH')}")
print(f"prompt={prompt}")
"#;
    fs::write(&script_path, script).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (event_log, session, ctx) = make_ctx(tmp.path(), Some(&bb_path), bb.clone(), None);

    let adapter = GenericCliAdapter::new(
        GenericCliConfig::new("cli-py", "python3").with_args([script_path.to_str().unwrap()]),
    );

    let outcome = adapter
        .execute(make_task("hello cli", BudgetLimits::default()), &ctx)
        .await
        .unwrap();
    assert!(outcome.verified);
    assert_eq!(outcome.termination, RunTermination::Completed);
    assert_eq!(session.status().await, SessionStatus::Completed);
    assert!(outcome.final_output.contains(&format!("cwd={}", tmp.path().display())));
    assert!(outcome.final_output.contains("sid=sess-test-1"));
    assert!(outcome.final_output.contains("aid=agent-test-1"));
    assert!(outcome.final_output.contains(&format!("bb={}", bb_path.display())));

    let events = event_log.all_events().await.unwrap();
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ExternalAgentOutput { stream, content, .. }
            if stream == "stderr" && content == "cli debug stderr"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ExternalAgentOutput { is_final: true, .. }
    )));

    // Non-zero exit -> Blocked
    let (_ev2, s2, ctx2) = make_ctx(tmp.path(), None, bb.clone(), None);
    let mut fail_task = make_task("FAIL", BudgetLimits::default());
    fail_task.static_system_prefix.clear();
    let fail_out = adapter.execute(fail_task, &ctx2).await.unwrap();
    assert!(!fail_out.verified);
    assert!(matches!(
        fail_out.termination,
        RunTermination::Blocked { ref reason } if reason.contains("7")
    ));
    assert_eq!(s2.status().await, SessionStatus::Failed);

    // Timeout -> BudgetExceeded
    let (_ev3, s3, ctx3) = make_ctx(tmp.path(), None, bb.clone(), None);
    let mut timeout_task = make_task(
        "SLEEP",
        BudgetLimits {
            max_wall_secs: 1,
            ..BudgetLimits::default()
        },
    );
    timeout_task.static_system_prefix.clear();
    let to_out = adapter.execute(timeout_task, &ctx3).await.unwrap();
    assert!(!to_out.verified);
    assert!(matches!(to_out.termination, RunTermination::BudgetExceeded { .. }));
    assert_eq!(s3.status().await, SessionStatus::Failed);

    // Cancellation -> CoreError::Cancelled
    let (_ev4, s4, ctx4) = make_ctx(tmp.path(), None, bb, None);
    let adapter_arc = Arc::new(adapter);
    let mut cancel_task = make_task("SLEEP", BudgetLimits::default());
    cancel_task.static_system_prefix.clear();
    let tid = cancel_task.task_id.clone();
    let exec_clone = Arc::clone(&adapter_arc);
    let handle = tokio::spawn(async move { exec_clone.execute(cancel_task, &ctx4).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    adapter_arc.cancel(&tid).await.unwrap();
    let err = handle.await.unwrap().unwrap_err();
    assert!(matches!(err, CoreError::Cancelled));
    assert_eq!(s4.status().await, SessionStatus::Cancelled);
}

