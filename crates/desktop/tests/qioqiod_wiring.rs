//! End-to-end integration tests wiring `qioqio-desktop` directly to a live `qioqiod`
//! (`UnifiedDaemonRuntime`) hosting BOTH:
//! 1. Live Gateway Control API (health, provider CRUD, usage summary with Bearer token)
//! 2. Live Harness multi-session IPC host (`EventDelta`, `PendingHitl`, `FollowUp`, `HitlDecision`).

use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{
    AgentId, EventEnvelope, EventPayload, ExecutorKind, FinishReason, SessionId, TokenUsage,
    ToolCallId, ToolOutput,
};
use qioqio_daemon::{
    AttachOptions, AttachTarget, DaemonHostConfig, IpcEndpoint, IpcListener, MockSessionBackend,
    PendingHitlItem,
};
use qioqio_desktop::domain::{SessionStatus, TimelineItem};
use qioqio_desktop::infra::http_client::{
    AgentHttpClient, CreateGatewayProviderRequest, GatewayEndpointConfig,
};
use qioqio_desktop::state::{DesktopStore, HarnessSessionBridge, HarnessUiDelta};
use qioqio_gateway_daemon::ServeOptions;
use qioqiod::{SubsystemMode, UnifiedDaemonOptions, UnifiedDaemonRuntime};
use serde_json::json;

#[test]
fn desktop_client_drives_live_qioqiod_gateway_and_harness_session_end_to_end() {
    let store_rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );
    let rt_for_store = Arc::clone(&store_rt);
    store_rt.block_on(async move {
    let tmp = tempfile::tempdir().expect("tempdir");
    let gw_home = tmp.path().join("gw-home");
    std::fs::create_dir_all(&gw_home).expect("mkdir gw-home");

    // 1. Boot real unified qioqiod (Harness + Gateway in one process).
    let rt = UnifiedDaemonRuntime::start(UnifiedDaemonOptions {
        mode: SubsystemMode::Unified,
        gateway: ServeOptions {
            ephemeral_ports: true,
            test_keychain: true,
            home_override: Some(gw_home.clone()),
            ..ServeOptions::default()
        },
    })
    .await
    .expect("start unified qioqiod");

    let ports = rt.gateway_ports().expect("gateway ports");
    let token_path = rt.gateway_runtime().expect("gw runtime").paths.control_token_file();
    let bearer_token = std::fs::read_to_string(&token_path)
        .expect("read 0600 control token")
        .trim()
        .to_owned();

    // 2. Verify GPUI Desktop AgentHttpClient against live Gateway Control API.
    let http = AgentHttpClient::new(10);
    http.configure_gateway(Some(GatewayEndpointConfig::loopback(
        ports.control,
        Some(bearer_token),
    )));

    let health = http.probe_health().await.expect("live health probe");
    assert!(health.ok, "expected healthy gateway: {health:?}");
    assert_eq!(health.status, 200);
    assert!(health.server_version.contains("qioqio-daemon"));

    let created = http
        .create_provider(&CreateGatewayProviderRequest {
            id: "desktop-live-test".to_owned(),
            name: "Desktop Live Test Provider".to_owned(),
            base_url: "http://127.0.0.1:19999".to_owned(),
            protocol: "openai-compat".to_owned(),
            local: true,
        })
        .await
        .expect("create provider via live Control API");
    assert!(!created.is_null());

    let providers = http.list_providers().await.expect("list live providers");
    assert!(
        providers.iter().any(|p| p.id == "desktop-live-test"),
        "created provider missing from GET /api/providers: {providers:?}"
    );

    let usage = http.fetch_usage_summary().await.expect("fetch live usage");
    assert!(usage.is_object(), "expected JSON usage object");

    http.delete_provider("desktop-live-test", true)
        .await
        .expect("delete provider via live Control API");
    let providers_after = http.list_providers().await.expect("list after delete");
    assert!(
        !providers_after.iter().any(|p| p.id == "desktop-live-test"),
        "deleted provider still present"
    );

    // 3. Register a live Harness session in qioqiod's MultiSessionManager & expose over local IPC.
    let sid = SessionId::from_string("desktop-live-sess-1");
    let (backend, notify_rx) = MockSessionBackend::new(sid.clone());
    let host = rt
        .harness()
        .expect("harness manager")
        .register_session(Arc::clone(&backend) as _, notify_rx, DaemonHostConfig::default())
        .await
        .expect("register session in MultiSessionManager");

    let sock_path = tmp.path().join("desktop-live.sock");
    let endpoint = IpcEndpoint::UnixSocket(sock_path);
    let listener = IpcListener::bind(&endpoint).await.expect("bind ipc");
    let serve_host = Arc::clone(&host);
    let serve_task = tokio::spawn(async move { listener.serve(serve_host).await });

    // 4. Attach Desktop's HarnessSessionBridge & feed deltas into DesktopStore.
    let mut store = DesktopStore::bootstrap(
        rt_for_store,
        tmp.path().join("desktop.toml"),
        tmp.path().join("desktop.db"),
        true,
        qioqio_desktop::infra::logging::TracingRingBuffer::new(),
    );
    let (thread_id, turn_id, _) = store
        .submit_composer_text("Run live qioqiod verification")
        .expect("prepare active assistant turn");

    let (bridge, mut delta_rx) = HarnessSessionBridge::connect(
        AttachTarget::Ipc(endpoint),
        AttachOptions::default(),
        thread_id.clone(),
        turn_id.clone(),
    )
    .await
    .expect("desktop bridge attach");

    bridge
        .send_follow_up("Fix the bug in src/lib.rs", Vec::new())
        .expect("send follow-up");

    // Simulate backend emitting real ToolCall, ToolResult, PendingHitl, and ModelResponse.
    let call_id = ToolCallId::from_string("tc-live-1");
    backend
        .emit_event(EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolCall {
                call_id: call_id.clone(),
                tool_name: "read".to_owned(),
                arguments: json!({"path": "src/lib.rs"}),
            },
        ))
        .await
        .expect("emit tool call");

    backend
        .emit_event(EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id,
                tool_name: "read".to_owned(),
                output: ToolOutput::ok("pub fn add(a: i32, b: i32) -> i32 { a + b }"),
                duration_ms: 14,
            },
        ))
        .await
        .expect("emit tool result");

    let hitl_rx = backend
        .raise_hitl(PendingHitlItem {
            request_id: "hitl-live-1".to_owned(),
            prompt: "Approve cargo test execution?".to_owned(),
            high_risk_reason: "standard workspace check".to_owned(),
        })
        .await;

    // Drain until ApprovalRequested arrives, then approve from Desktop bridge!
    let mut saw_tool = false;
    let mut saw_hitl = false;
    for _ in 0..8 {
        let delta = tokio::time::timeout(Duration::from_secs(3), delta_rx.recv())
            .await
            .expect("delta recv timeout")
            .expect("delta channel open");
        if matches!(delta, HarnessUiDelta::ToolUpdate { .. }) {
            saw_tool = true;
        }
        if matches!(delta, HarnessUiDelta::ApprovalRequested { .. }) {
            saw_hitl = true;
            store.apply_harness_delta(delta);
            break;
        }
        store.apply_harness_delta(delta);
    }
    assert!(saw_tool, "expected ToolUpdate delta from live daemon");
    assert!(saw_hitl, "expected ApprovalRequested delta from live daemon");
    assert_eq!(
        store.active_thread().expect("thread").status,
        SessionStatus::PendingApproval
    );

    bridge
        .resolve_hitl("hitl-live-1", true, Some("approved from GPUI".to_owned()))
        .expect("send HITL approval");
    let resolution = tokio::time::timeout(Duration::from_secs(3), hitl_rx)
        .await
        .expect("hitl resolution timeout")
        .expect("hitl oneshot");
    assert!(resolution.approved);

    // Emit final ModelResponse and verify DesktopStore completes the turn with live markdown.
    backend
        .emit_event(EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "haiku".to_owned(),
                content: "Live qioqiod turn completed successfully.".to_owned(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    input_tokens: 120,
                    output_tokens: 42,
                    ..TokenUsage::default()
                },
                finish_reason: FinishReason::Stop,
            },
        ))
        .await
        .expect("emit model response");

    let mut saw_complete = false;
    for _ in 0..8 {
        let delta = tokio::time::timeout(Duration::from_secs(3), delta_rx.recv())
            .await
            .expect("completion delta timeout")
            .expect("delta channel open");
        let is_done = matches!(delta, HarnessUiDelta::TurnComplete { .. });
        store.apply_harness_delta(delta);
        if is_done {
            saw_complete = true;
            break;
        }
    }
    assert!(saw_complete, "expected TurnComplete delta");
    assert_eq!(
        store.active_thread().expect("thread").status,
        SessionStatus::Completed
    );

    let timeline = store.timelines.get(&thread_id).expect("timeline");
    let assistant_turn = timeline
        .iter()
        .find_map(|item| match item {
            TimelineItem::AssistantTurn { id, markdown, work_log, .. } if id == &turn_id => {
                Some((markdown.as_str(), work_log.len()))
            }
            _ => None,
        })
        .expect("assistant turn present");
    assert!(assistant_turn.0.contains("Live qioqiod turn completed successfully."));
    assert_eq!(assistant_turn.1, 1);

    assert_eq!(backend.recorded_follow_ups().await.len(), 1);

    bridge.detach().expect("detach bridge");
    let exit_code = rt.shutdown().await.expect("shutdown unified qioqiod");
    assert_eq!(exit_code, 0);
    let _ = tokio::time::timeout(Duration::from_secs(2), serve_task).await;
    drop(store);
    });
}
