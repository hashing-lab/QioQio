//! End-to-end integration tests wiring `qioqio-desktop` directly to a live `qioqiod`
//! (`UnifiedDaemonRuntime`) hosting BOTH:
//! 1. Live Gateway Control API (auto-configured via DesktopConfig + 0600 token file:
//!    health, provider CRUD, usage summary — zero plaintext secrets in desktop.toml)
//! 2. Live Harness multi-session IPC via `UnifiedDaemonRuntime::host_session(...)`
//!    (`EventDelta`, `PendingHitl`, `DesktopStore::resolve_approval`, `stop_active_stream`).

use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{
    AgentId, EventEnvelope, EventPayload, ExecutorKind, FinishReason, SessionId, TokenUsage,
    ToolCallId, ToolOutput,
};
use qioqio_daemon::{
    AttachOptions, AttachTarget, DaemonHostConfig, IpcEndpoint, MockSessionBackend, PendingHitlItem,
};
use qioqio_desktop::domain::{ApprovalDecision, SessionStatus, TimelineItem};
use qioqio_desktop::infra::config::DesktopConfig;
use qioqio_desktop::infra::http_client::CreateGatewayProviderRequest;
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

        // 1. Boot real unified qioqiod (Harness + Gateway in one process) with session registry snapshot.
        let registry_path = tmp.path().join("run").join("qioqiod-sessions.json");
        let rt = UnifiedDaemonRuntime::start(UnifiedDaemonOptions {
            mode: SubsystemMode::Unified,
            gateway: ServeOptions {
                ephemeral_ports: true,
                test_keychain: true,
                home_override: Some(gw_home.clone()),
                ..ServeOptions::default()
            },
            session_registry_path: Some(registry_path.clone()),
            remote_hub_bind: None,
        })
        .await
        .expect("start unified qioqiod");

        let ports = rt.gateway_ports().expect("gateway ports");
        let token_path = rt
            .gateway_runtime()
            .expect("gw runtime")
            .paths
            .control_token_file();
        let raw_secret_token = std::fs::read_to_string(&token_path)
            .expect("read 0600 token")
            .trim()
            .to_owned();

        // 2. Persist DesktopConfig pointing to live qioqiod via token_path (no plaintext token in TOML!).
        let cfg_path = tmp.path().join("desktop.toml");
        let cfg = DesktopConfig {
            gateway_base_url: Some(format!("http://127.0.0.1:{}", ports.control)),
            gateway_token_path: Some(token_path.display().to_string()),
            session_registry_path: Some(registry_path.display().to_string()),
            ..DesktopConfig::default()
        };
        cfg.save(&cfg_path).expect("save desktop.toml");
        let saved_toml = std::fs::read_to_string(&cfg_path).expect("read desktop.toml");
        assert!(
            !saved_toml.contains(&raw_secret_token),
            "plaintext gateway token must never be persisted into desktop.toml"
        );

        // 3. Bootstrap DesktopStore — automatically wires AgentHttpClient from desktop.toml.
        let mut store = DesktopStore::bootstrap(
            Arc::clone(&rt_for_store),
            cfg_path.clone(),
            tmp.path().join("desktop.db"),
            true,
            qioqio_desktop::infra::logging::TracingRingBuffer::new(),
        );

        let health = store.http_client.probe_health().await.expect("live health");
        assert!(health.ok, "expected healthy gateway: {health:?}");
        assert_eq!(health.status, 200);
        assert!(health.server_version.contains("qioqio-daemon"));

        let created = store
            .http_client
            .create_provider(&CreateGatewayProviderRequest {
                model_limits: serde_json::from_value(json!({
                    "desktop-a":{"contextWindow":131072,"maxOutputTokens":8192}
                })).unwrap(),
                id: "desktop-live-test".to_owned(),
                name: "Desktop Live Test Provider".to_owned(),
                base_url: "http://127.0.0.1:19999".to_owned(),
                protocol: "openai-compat".to_owned(),
                local: true,
                discovered_models: None,
            })
            .await
            .expect("create provider via live Control API");
        assert!(!created.is_null());

        let providers = store
            .http_client
            .list_providers()
            .await
            .expect("list live providers");
        let created_prov = providers
            .iter()
            .find(|p| p.id == "desktop-live-test")
            .expect("created provider present");
        assert_eq!(created_prov.display_name(), "Desktop Live Test Provider");
        assert!(!created_prov.key_stored);
        assert_eq!(created_prov.model_limits["desktop-a"].context_window, Some(131072));
        assert!(created_prov.discovered_models.as_ref().unwrap().iter().any(|m| m == "desktop-a"));
        for (value, expected) in [(json!({"maxOutputTokens":4096}), Some(4096)), (json!({}), None)] {
            let patch = qioqio_desktop::infra::http_client::UpdateGatewayProviderRequest {
                model_limits: serde_json::from_value(json!({"desktop-a":value})).unwrap(),
                name: created_prov.name.clone(),
                base_url: created_prov.base_url.clone(),
                protocol: created_prov.protocol.clone(),
                local: true,
            };
            store.http_client.update_provider_metadata(&created_prov.id, &patch).await.unwrap();
            let list = store.http_client.list_providers().await.unwrap();
            let saved = list.iter().find(|p| p.id == created_prov.id).unwrap();
            assert_eq!(saved.model_limits.get("desktop-a").and_then(|m| m.max_output_tokens), expected);
            assert_eq!(saved.model_limits.contains_key("desktop-a"), expected.is_some());
        }

        // M4.2 real Keychain write, provider enable/disable toggle, and Keychain clear (zero secret leak!)
        let test_secret = "sk-qioqio-live-keychain-secret-98765";
        store
            .http_client
            .put_provider_key("desktop-live-test", test_secret)
            .await
            .expect("write provider key to live daemon keychain");
        let after_key = store
            .http_client
            .list_providers()
            .await
            .expect("list after key write");
        assert!(
            after_key
                .iter()
                .find(|p| p.id == "desktop-live-test")
                .expect("provider")
                .key_stored,
            "expected key_stored=true after PUT /api/providers/{{id}}/key"
        );
        assert!(
            store
                .http_client
                .recent_traces()
                .iter()
                .all(|t| !t.note.contains(test_secret) && !t.endpoint.contains(test_secret)),
            "API key must never appear in desktop HTTP trace logs"
        );

        store
            .http_client
            .set_provider_enabled("desktop-live-test", false)
            .await
            .expect("disable provider via PATCH");
        let after_disable = store
            .http_client
            .list_providers()
            .await
            .expect("list after disable");
        assert!(
            !after_disable
                .iter()
                .find(|p| p.id == "desktop-live-test")
                .expect("provider")
                .enabled
        );

        store
            .http_client
            .delete_provider_key("desktop-live-test")
            .await
            .expect("clear provider key from keychain");
        let after_clear = store
            .http_client
            .list_providers()
            .await
            .expect("list after key clear");
        assert!(
            !after_clear
                .iter()
                .find(|p| p.id == "desktop-live-test")
                .expect("provider")
                .key_stored
        );

        // M4.2 live Routing dry-run, Subscriptions, Model Catalog, Integrations & Diagnostics checks
        let dry_run = store
            .http_client
            .dry_run_rule(&qioqio_contract::api::DryRunInput {
                app_stable_key: None,
                host: "api.anthropic.com".to_owned(),
                port: 443,
                path: Some("/v1/messages".to_owned()),
                method: Some("POST".to_owned()),
                ingress_mode: qioqio_contract::api::IngressMode::SystemProxy,
            })
            .await
            .expect("live POST /api/rules/dry-run");
        assert!(!dry_run.decision.is_empty());

        let _subs = store
            .http_client
            .list_subscriptions()
            .await
            .expect("live GET /api/subscriptions");
        let _catalog = store
            .http_client
            .list_model_catalog()
            .await
            .expect("live GET /api/models/catalog");
        let _agents = store
            .http_client
            .list_discovered_agents()
            .await
            .expect("live GET /api/discovery");
        let _caps = store
            .http_client
            .fetch_capabilities_snapshot()
            .await
            .expect("live GET /api/capabilities/snapshot");
        let _ext_pairs = store
            .http_client
            .list_extension_pair_pending()
            .await
            .expect("live GET /api/extension/pair/pending");
        let endpoints = store
            .http_client
            .list_endpoints()
            .await
            .expect("live GET /api/endpoints");
        assert!(!endpoints.is_empty(), "expected builtin LLM endpoints");
        let _bypass = store
            .http_client
            .fetch_bypass()
            .await
            .expect("live GET /api/bypass");
        let diag_checks = store
            .http_client
            .run_diagnostics_checks()
            .await
            .expect("live POST /api/diagnostics/checks");
        assert!(!diag_checks.is_empty(), "expected live diagnostic checks");

        let usage = store
            .http_client
            .fetch_usage_summary()
            .await
            .expect("fetch live usage");
        assert!(usage.is_object());

        let typed_usage = store
            .http_client
            .fetch_usage_report()
            .await
            .expect("fetch typed UsageReport");
        assert!(typed_usage.buckets.is_empty());

        let recent_requests = store
            .http_client
            .fetch_recent_requests(10)
            .await
            .expect("fetch typed RequestsPage");
        assert!(recent_requests.requests.is_empty());

        let runtime_status = store
            .http_client
            .fetch_runtime_status()
            .await
            .expect("fetch live RuntimeStatus");
        assert_eq!(runtime_status.frontend.port, ports.frontend);

        let rules = store
            .http_client
            .list_rules()
            .await
            .expect("list live Gateway rules");
        assert!(
            rules.iter().any(|r| r.id == "default"),
            "expected canonical default rule, got: {rules:?}"
        );

        let approvals = store
            .http_client
            .list_capability_approvals()
            .await
            .expect("list live Gateway capability approvals");
        assert!(approvals.pending.is_empty());

        store
            .http_client
            .delete_provider("desktop-live-test", true)
            .await
            .expect("delete provider via live Control API");
        assert!(
            !store
                .http_client
                .list_providers()
                .await
                .expect("list after delete")
                .iter()
                .any(|p| p.id == "desktop-live-test")
        );

        // 4. Host TWO live Harness sessions via UnifiedDaemonRuntime::host_session() and verify discovery.
        let sid = SessionId::from_string("desktop-live-sess-1");
        let (backend, notify_rx) = MockSessionBackend::new(sid.clone());
        let endpoint = IpcEndpoint::UnixSocket(tmp.path().join("desktop-live.sock"));
        let hosted = rt
            .host_session(
                Arc::clone(&backend) as _,
                notify_rx,
                DaemonHostConfig::default(),
                endpoint.clone(),
            )
            .await
            .expect("host session 1 via qioqiod");
        assert_eq!(hosted.session_id, sid);

        let sid2 = SessionId::from_string("desktop-live-sess-2");
        let (backend2, notify_rx2) = MockSessionBackend::new(sid2.clone());
        let endpoint2 = IpcEndpoint::UnixSocket(tmp.path().join("desktop-live-2.sock"));
        rt.host_session(
            Arc::clone(&backend2) as _,
            notify_rx2,
            DaemonHostConfig::default(),
            endpoint2.clone(),
        )
        .await
        .expect("host session 2 via qioqiod");

        let registry_raw =
            std::fs::read_to_string(&registry_path).expect("read qioqiod-sessions.json");
        assert!(
            !registry_raw.contains(&raw_secret_token),
            "session registry snapshot must never contain gateway auth secrets"
        );
        assert_eq!(store.refresh_discovered_sessions(), 2);
        let discovered_1 = store
            .discovered_sessions
            .iter()
            .find(|s| s.session_id == "desktop-live-sess-1")
            .expect("session 1 discovered");
        let discovered_ep = IpcEndpoint::from_target_string(
            discovered_1
                .ipc_target
                .as_deref()
                .expect("ipc_target present"),
        );
        assert_eq!(discovered_ep, endpoint);

        // Switching between discovered sessions binds dedicated threads and reuses on re-select.
        let t1 = store.ensure_live_session_thread("desktop-live-sess-1");
        let t2 = store.ensure_live_session_thread("desktop-live-sess-2");
        assert_ne!(t1, t2);
        assert_eq!(store.ensure_live_session_thread("desktop-live-sess-1"), t1);

        // Unhosting session 2 updates discovery immediately.
        assert!(rt.unhost_session(&sid2).await.expect("unhost session 2"));
        assert_eq!(store.refresh_discovered_sessions(), 1);
        assert_eq!(store.discovered_sessions[0].session_id, "desktop-live-sess-1");

        // Bootstrapping a fresh DesktopStore auto-discovers the active qioqiod session on launch.
        let fresh_store = DesktopStore::bootstrap(
            rt_for_store,
            cfg_path,
            tmp.path().join("desktop-fresh.db"),
            true,
            qioqio_desktop::infra::logging::TracingRingBuffer::new(),
        );
        assert_eq!(fresh_store.discovered_sessions.len(), 1);
        assert_eq!(
            fresh_store.discovered_sessions[0].session_id,
            "desktop-live-sess-1"
        );
        drop(fresh_store);

        // 5. Attach Desktop's HarnessSessionBridge using discovered IPC target.
        let (thread_id, turn_id, _) = store
            .submit_composer_text("Run live qioqiod verification")
            .expect("prepare active assistant turn");

        let (bridge, mut delta_rx) = HarnessSessionBridge::connect(
            AttachTarget::Ipc(discovered_ep),
            AttachOptions::default(),
            thread_id.clone(),
            turn_id.clone(),
        )
        .await
        .expect("desktop bridge attach");

        bridge
            .send_follow_up("Fix the bug in src/lib.rs", Vec::new())
            .expect("send follow-up");
        store.active_harness_bridge = Some(bridge.clone());

        // Emit real ToolCall, ToolResult, and PendingHitl from backend.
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
                options: Vec::new(),
                default_option: None,
                high_risk: false,
                is_ask_user: false,
            })
            .await;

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
        assert!(saw_tool);
        assert!(saw_hitl);
        assert_eq!(
            store.active_thread().expect("thread").status,
            SessionStatus::PendingApproval
        );

        // Verify UI's DesktopStore::resolve_approval() forwards real HitlDecision to qioqiod!
        store.resolve_approval("hitl-live-1", ApprovalDecision::AllowOnce);
        let resolution = tokio::time::timeout(Duration::from_secs(3), hitl_rx)
            .await
            .expect("hitl resolution timeout")
            .expect("hitl oneshot");
        assert!(resolution.approved);

        // Verify UI's DesktopStore::stop_active_stream() forwards CancelCurrentTurn!
        store.stop_active_stream();
        let mut cancel_seen = false;
        for _ in 0..20 {
            if !backend.recorded_cancels().await.is_empty() {
                cancel_seen = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(cancel_seen, "expected CancelCurrentTurn forwarded to qioqiod");

        // Emit final ModelResponse and verify turn completes in DesktopStore.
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
                    reasoning_content: None,
                    opaque_state: None,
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
        assert!(saw_complete);
        assert_eq!(
            store.active_thread().expect("thread").status,
            SessionStatus::Completed
        );

        let timeline = store.timelines.get(&thread_id).expect("timeline");
        let assistant_turn = timeline
            .iter()
            .find_map(|item| match item {
                TimelineItem::AssistantTurn {
                    id,
                    markdown,
                    work_log,
                    ..
                } if id == &turn_id => Some((markdown.as_str(), work_log.len())),
                _ => None,
            })
            .expect("assistant turn present");
        assert!(assistant_turn.0.contains("Live qioqiod turn completed successfully."));
        assert_eq!(assistant_turn.1, 1);
        assert_eq!(backend.recorded_follow_ups().await.len(), 1);

        bridge.detach().expect("detach bridge");
        assert_eq!(rt.shutdown().await.expect("clean qioqiod shutdown"), 0);
        drop(store);
    });
}

#[test]
fn oauth_subscriptions_and_cliproxyapi_v1_gateway_end_to_end() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime"),
    );
    let rt_clone = Arc::clone(&rt);
    rt.block_on(async move {
        // 1. Spawn a local mock upstream simulating BOTH Codex /responses SSE and Anthropic /v1/messages JSON
        let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let mock_port = mock_listener.local_addr().expect("mock addr").port();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = mock_listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                let resp = if req_str.starts_with("POST /responses ") {
                    let body = concat!(
                        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"LIVE_CODEX_OAUTH_OK\"}\n\n",
                        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":8,\"output_tokens\":4}}}\n\n"
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if req_str.starts_with("POST /v1/chat/completions ") {
                    let body = req_str.split_once("\r\n\r\n").unwrap().1;
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                } else if req_str.starts_with("POST /v1/messages ") {
                    let body = r#"{"id":"msg_e2e","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"LIVE_CLAUDE_OAUTH_OK"}],"stop_reason":"end_turn","usage":{"input_tokens":6,"output_tokens":3}}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        // 2. Boot real ephemeral unified qioqiod
        let tmp = tempfile::tempdir().expect("tempdir");
        let gw_home = tmp.path().join("gw-home");
        std::fs::create_dir_all(&gw_home).expect("mkdir gw-home");
        let daemon = UnifiedDaemonRuntime::start(UnifiedDaemonOptions {
            mode: SubsystemMode::Unified,
            gateway: ServeOptions {
                ephemeral_ports: true,
                test_keychain: true,
                home_override: Some(gw_home.clone()),
                ..ServeOptions::default()
            },
            session_registry_path: None,
            remote_hub_bind: None,
        })
        .await
        .expect("start unified qioqiod");

        let ports = daemon.gateway_ports().expect("gateway ports");
        let token_path = daemon
            .gateway_runtime()
            .expect("gw runtime")
            .paths
            .control_token_file();
        let token = std::fs::read_to_string(&token_path)
            .expect("read token")
            .trim()
            .to_owned();
        let base_url = format!("http://127.0.0.1:{}", ports.control);

        // 3. Import both Codex OAuth and Claude OAuth subscriptions via Desktop's AgentHttpClient
        let client = qioqio_desktop::infra::http_client::AgentHttpClient::new(0);
        client.configure_gateway(Some(
            qioqio_desktop::infra::http_client::GatewayEndpointConfig::loopback(
                ports.control,
                Some(token.clone()),
            ),
        ));

        client
            .create_subscription(json!({
                "id": "codex-e2e",
                "providerId": "openai",
                "adapterId": "openai_chatgpt",
                "label": "Codex E2E OAuth",
                "enabled": true,
                "authMethod": "oauth_pkce",
                "adapterConfig": {
                    "backendBaseUrl": format!("http://127.0.0.1:{mock_port}")
                },
                "availableModels": ["gpt-5.3-codex"]
            }))
            .await
            .expect("create codex sub");
        client
            .import_subscription_tokens(
                "codex-e2e",
                json!({
                    "directAccessToken": "codex-live-oauth-token",
                    "directRefreshToken": "codex-live-refresh",
                    "accountIdentity": "tester@example.com",
                    "planType": "pro"
                }),
            )
            .await
            .expect("import codex sub tokens");

        client
            .create_subscription(json!({
                "id": "claude-e2e",
                "providerId": "anthropic",
                "adapterId": "claude_oauth",
                "label": "Claude E2E OAuth",
                "enabled": true,
                "authMethod": "oauth_pkce",
                "adapterConfig": {
                    "apiBaseUrl": format!("http://127.0.0.1:{mock_port}")
                },
                "availableModels": ["claude-sonnet-4-6"]
            }))
            .await
            .expect("create claude sub");
        client
            .import_subscription_tokens(
                "claude-e2e",
                json!({
                    "directAccessToken": "claude-live-oauth-token",
                    "directRefreshToken": "claude-live-refresh",
                    "planType": "max"
                }),
            )
            .await
            .expect("import claude sub tokens");

        // 4. Call CLIProxyAPI-style /v1/models, /v1/chat/completions, and /v1/messages as an external agent
        let http = reqwest::Client::new();
        let models_resp: serde_json::Value = http
            .get(format!("{base_url}/v1/models"))
            .bearer_auth(&token)
            .send()
            .await
            .expect("GET /v1/models")
            .json()
            .await
            .expect("decode /v1/models");
        let model_ids: Vec<&str> = models_resp["data"]
            .as_array()
            .expect("models data array")
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect();
        assert!(model_ids.contains(&"gpt-5.3-codex"), "missing codex model: {model_ids:?}");
        assert!(model_ids.contains(&"claude-sonnet-4-6"), "missing claude model: {model_ids:?}");

        // A local upstream echoes the forwarded JSON so we can inspect its real budget.
        client.create_provider(&CreateGatewayProviderRequest {
            id: "limits-echo".into(),
            name: "Limits echo".into(),
            protocol: "openai-compat".into(),
            base_url: format!("http://127.0.0.1:{mock_port}/v1"),
            local: true,
            discovered_models: None,
            model_limits: serde_json::from_value(json!({
                "limited-model":{"contextWindow":32768,"maxOutputTokens":2048}
            })).unwrap(),
        }).await.unwrap();
        for (requested, expected) in [(8192, 2048), (256, 256)] {
            let echoed: serde_json::Value = http.post(format!("{base_url}/v1/chat/completions"))
                .bearer_auth(&token)
                .json(&json!({
                    "model":"limited-model", "max_tokens":requested,
                    "messages":[{"role":"user","content":"test"}]
                }))
                .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
            assert_eq!(echoed["max_tokens"], expected);
        }

        // OpenAI /v1/chat/completions routed to Codex OAuth subscription
        let chat_resp: serde_json::Value = http
            .post(format!("{base_url}/v1/chat/completions"))
            .bearer_auth(&token)
            .json(&json!({
                "model": "gpt-5.3-codex",
                "messages": [{"role": "user", "content": "ping"}]
            }))
            .send()
            .await
            .expect("POST /v1/chat/completions")
            .json()
            .await
            .expect("decode chat completion");
        assert_eq!(
            chat_resp["choices"][0]["message"]["content"],
            "LIVE_CODEX_OAUTH_OK"
        );

        // Anthropic /v1/messages using standard x-api-key header routed to Claude OAuth subscription
        let msg_resp: serde_json::Value = http
            .post(format!("{base_url}/v1/messages"))
            .header("x-api-key", &token)
            .header("anthropic-version", "2023-06-01")
            .json(&json!({
                "model": "claude-sonnet-4-6",
                "max_tokens": 128,
                "messages": [{"role": "user", "content": "ping"}]
            }))
            .send()
            .await
            .expect("POST /v1/messages")
            .json()
            .await
            .expect("decode anthropic message");
        assert_eq!(msg_resp["content"][0]["text"], "LIVE_CLAUDE_OAUTH_OK");

        assert_eq!(daemon.shutdown().await.expect("clean shutdown"), 0);
        drop(rt_clone);
    });
}
