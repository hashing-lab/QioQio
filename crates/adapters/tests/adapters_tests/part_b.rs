use super::*;

#[tokio::test]
async fn acp_agent_adapter_handshake_mcp_injection_streaming_and_permissions() {
    let tmp = TempDir::new().unwrap();
    let capture_path = tmp.path().join("acp_capture.json");
    let bb_path = tmp.path().join("blackboard.db");
    let script_path = write_mock_acp_script(tmp.path(), &capture_path);

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (event_log, session, ctx) = make_ctx(tmp.path(), Some(&bb_path), bb.clone(), None);

    let cfg = AcpAgentAdapterConfig::new("acp-mock", "mock-acp", "python3")
        .with_args([script_path.to_str().unwrap()])
        .with_blackboard_mcp_command("/usr/local/bin/qioqio-harness")
        .with_mcp_server(AcpMcpServerSpec::new("extra-tools", "/bin/true").with_args(["--serve"]))
        .with_permission_policy(AcpPermissionPolicy::ApproveSafeOnly);

    let adapter = AcpAgentAdapter::new(cfg);
    let outcome = adapter
        .execute(make_task("inspect codebase", BudgetLimits::default()), &ctx)
        .await
        .unwrap();

    assert!(outcome.verified);
    assert_eq!(outcome.termination, RunTermination::Completed);
    assert_eq!(outcome.final_output, "safe=allow-once; write=reject-once");
    assert_eq!(outcome.usage.input_tokens, 120);
    assert_eq!(session.status().await, SessionStatus::Completed);

    // Check captured session/new payload and environment
    let captured: Value = serde_json::from_str(&fs::read_to_string(&capture_path).unwrap()).unwrap();
    assert_eq!(captured["cwd"], tmp.path().display().to_string());
    assert_eq!(captured["env"]["QIOQIO_SESSION_ID"], "sess-test-1");
    assert_eq!(captured["env"]["QIOQIO_AGENT_ID"], "agent-test-1");
    assert_eq!(
        captured["env"]["QIOQIO_BLACKBOARD_PATH"],
        bb_path.display().to_string()
    );

    let mcp_servers = captured["mcpServers"].as_array().unwrap();
    assert_eq!(mcp_servers.len(), 2);
    let bb_mcp = mcp_servers
        .iter()
        .find(|s| s["name"] == "qioqio-blackboard")
        .unwrap();
    assert_eq!(bb_mcp["command"], "/usr/local/bin/qioqio-harness");
    assert_eq!(
        bb_mcp["args"],
        json!(["bb-mcp", "--blackboard", bb_path.display().to_string()])
    );

    // Check EventLog normalization + valid parent_id lineage
    let events = event_log.all_events().await.unwrap();
    let head = outcome.head_event_id.unwrap();
    let lineage = event_log.lineage(&head).await.unwrap();
    assert_eq!(lineage.len(), events.len());

    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ExternalAgentOutput { stream, content, .. }
            if stream == "thought" && content == "thinking first"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ExternalAgentOutput { stream, .. } if stream == "plan"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ToolCall { tool_name, .. } if tool_name == "read_file"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ToolResult { output, .. } if !output.is_error
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::HookDecision { decision, .. } if decision == "allow"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::HookDecision { decision, .. } if decision == "deny"
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ExternalAgentOutput { stream, content, .. }
            if stream == "stderr" && content.contains("mock-acp stderr line")
    )));
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::ExternalAgentOutput { is_final: true, .. }
    )));

    // Custom callback (HITL hook) can selectively approve/deny
    let observed_titles = Arc::new(Mutex::new(Vec::new()));
    let obs_clone = Arc::clone(&observed_titles);
    let custom_cfg = AcpAgentAdapterConfig::new("acp-custom", "mock-acp", "python3")
        .with_args([script_path.to_str().unwrap()])
        .with_auto_inject_blackboard_mcp(false)
        .with_permission_policy(AcpPermissionPolicy::Custom(Arc::new(move |req| {
            obs_clone.lock().unwrap().push(req.title.clone());
            if req.tool_name.as_deref() == Some("write_file") {
                AcpPermissionDecision::Deny {
                    reason: "HITL denied .env write".to_owned(),
                }
            } else {
                AcpPermissionDecision::Approve {
                    prefer_always: false,
                }
            }
        })));
    let custom_adapter = AcpAgentAdapter::new(custom_cfg);
    let (_ev2, _s2, ctx2) = make_ctx(tmp.path(), None, bb.clone(), None);
    let custom_out = custom_adapter
        .execute(make_task("custom policy", BudgetLimits::default()), &ctx2)
        .await
        .unwrap();
    assert_eq!(custom_out.final_output, "safe=allow-once; write=reject-once");
    assert_eq!(observed_titles.lock().unwrap().len(), 2);

    // AsyncCustom callback also works without deadlocking
    let async_cfg = AcpAgentAdapterConfig::new("acp-async-custom", "mock-acp", "python3")
        .with_args([script_path.to_str().unwrap()])
        .with_auto_inject_blackboard_mcp(false)
        .with_permission_policy(AcpPermissionPolicy::AsyncCustom(Arc::new(|_req| {
            Box::pin(async move { AcpPermissionDecision::Deny { reason: "async hitl deny".to_owned() } })
        })));
    let async_adapter = AcpAgentAdapter::new(async_cfg);
    let (_ev3, _s3, ctx3) = make_ctx(tmp.path(), None, bb.clone(), None);
    let async_out = async_adapter
        .execute(make_task("async policy", BudgetLimits::default()), &ctx3)
        .await
        .unwrap();
    assert_eq!(async_out.final_output, "safe=reject-once; write=reject-once");

    // ApproveAll and DenyAll policies
    let approve_all_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-approve-all", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::ApproveAll),
    );
    let (_ev4, _s4, ctx4) = make_ctx(tmp.path(), None, bb.clone(), None);
    let approve_all_out = approve_all_adapter
        .execute(make_task("approve all", BudgetLimits::default()), &ctx4)
        .await
        .unwrap();
    assert_eq!(
        approve_all_out.final_output,
        "safe=allow-once; write=allow-once"
    );

    let deny_all_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-deny-all", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::DenyAll),
    );
    let (_ev5, _s5, ctx5) = make_ctx(tmp.path(), None, bb, None);
    let deny_all_out = deny_all_adapter
        .execute(make_task("deny all", BudgetLimits::default()), &ctx5)
        .await
        .unwrap();
    assert_eq!(
        deny_all_out.final_output,
        "safe=reject-once; write=reject-once"
    );
}

#[tokio::test]
async fn acp_agent_adapter_circuit_breakers_cancel_and_presets() {
    let tmp = TempDir::new().unwrap();
    let capture_path = tmp.path().join("acp_capture2.json");
    let script_path = write_mock_acp_script(tmp.path(), &capture_path);
    let bb = Arc::new(InMemoryBlackboardStore::new());

    let adapter = Arc::new(AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-breakers", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false),
    ));

    // 1. Token budget circuit breaker
    let (_e1, s1, c1) = make_ctx(tmp.path(), None, bb.clone(), None);
    let token_out = adapter
        .execute(
            make_task(
                "MODE_HIGH_USAGE",
                BudgetLimits {
                    max_tokens: 1000,
                    max_wall_secs: 10,
                    ..BudgetLimits::default()
                },
            ),
            &c1,
        )
        .await
        .unwrap();
    assert!(!token_out.verified);
    assert!(matches!(
        token_out.termination,
        RunTermination::BudgetExceeded { ref reason } if reason.contains("max_tokens")
    ));
    assert_eq!(s1.status().await, SessionStatus::Failed);

    // 2. Wall timeout circuit breaker
    let (_e2, s2, c2) = make_ctx(tmp.path(), None, bb.clone(), None);
    let wall_out = adapter
        .execute(
            make_task(
                "MODE_SLOW",
                BudgetLimits {
                    max_wall_secs: 1,
                    ..BudgetLimits::default()
                },
            ),
            &c2,
        )
        .await
        .unwrap();
    assert!(!wall_out.verified);
    assert!(matches!(
        wall_out.termination,
        RunTermination::BudgetExceeded { ref reason } if reason.contains("max_wall_secs")
    ));
    assert_eq!(s2.status().await, SessionStatus::Failed);

    // 3. Refusal -> RunTermination::Blocked
    let (_e3, s3, c3) = make_ctx(tmp.path(), None, bb.clone(), None);
    let ref_out = adapter
        .execute(make_task("MODE_REFUSAL", BudgetLimits::default()), &c3)
        .await
        .unwrap();
    assert!(!ref_out.verified);
    assert!(matches!(ref_out.termination, RunTermination::Blocked { .. }));
    assert_eq!(s3.status().await, SessionStatus::Failed);

    // 4. Cancellation via AcpAgentAdapter::cancel(&task_id)
    let (_e4, s4, c4) = make_ctx(tmp.path(), None, bb, None);
    let slow_task = make_task("MODE_SLOW", BudgetLimits::default());
    let tid = slow_task.task_id.clone();
    let adapter_clone = Arc::clone(&adapter);
    let handle = tokio::spawn(async move { adapter_clone.execute(slow_task, &c4).await });
    tokio::time::sleep(Duration::from_millis(120)).await;
    adapter.cancel(&tid).await.unwrap();
    let err = handle.await.unwrap().unwrap_err();
    assert!(matches!(err, CoreError::Cancelled));
    assert_eq!(s4.status().await, SessionStatus::Cancelled);

    // 5. Verify all 5 presets
    let presets = [
        ("pi", AcpAgentAdapterConfig::pi_acp("pi"), "pi-acp", "pi-acp", vec![]),
        (
            "claude",
            AcpAgentAdapterConfig::claude_code("claude"),
            "claude-agent-acp",
            "npx",
            vec!["-y", "@agentclientprotocol/claude-agent-acp"],
        ),
        (
            "codex",
            AcpAgentAdapterConfig::codex("codex"),
            "codex-acp",
            "npx",
            vec!["-y", "@zed-industries/codex-acp"],
        ),
        (
            "gemini",
            AcpAgentAdapterConfig::gemini_cli("gemini"),
            "gemini-cli",
            "gemini-cli",
            vec!["--acp"],
        ),
        (
            "opencode",
            AcpAgentAdapterConfig::opencode("opencode"),
            "opencode",
            "opencode",
            vec!["acp"],
        ),
    ];

    for (id, cfg, expected_adapter, expected_cmd, expected_args) in presets {
        assert_eq!(cfg.id, id);
        assert_eq!(cfg.adapter_name, expected_adapter);
        assert_eq!(cfg.command, std::path::Path::new(expected_cmd));
        let expected_args_owned: Vec<String> = expected_args.into_iter().map(str::to_owned).collect();
        assert_eq!(cfg.args, expected_args_owned);
        let a = AcpAgentAdapter::new(cfg);
        assert_eq!(
            a.kind(),
            ExecutorKind::Acp {
                adapter: expected_adapter.to_owned()
            }
        );
        assert!(a.capabilities().supports_mcp);
        assert!(a.capabilities().supports_blackboard);
        assert!(a.capabilities().supports_cancel);
    }
}

#[test]
fn adapter_error_maps_cleanly_to_core_error() {
    assert!(matches!(
        CoreError::from(AdapterError::Cancelled),
        CoreError::Cancelled
    ));
    assert!(matches!(
        CoreError::from(AdapterError::Timeout("slow".to_owned())),
        CoreError::BudgetExceeded(_)
    ));
    assert!(matches!(
        CoreError::from(AdapterError::Acp("bad frame".to_owned())),
        CoreError::InvalidState(_)
    ));
    assert!(matches!(
        CoreError::from(AdapterError::Mcp("bad rpc".to_owned())),
        CoreError::InvalidState(_)
    ));
}

