use crate::api::*;
use crate::version::CONTRACT_VERSION;
use std::collections::BTreeMap;

#[test]
fn babeltele_contract_types_roundtrip_camel_case() {
    let mut agents = BTreeMap::new();
    agents.insert("claude".to_string(), BabelTeleMode::Direct);
    agents.insert("codex".to_string(), BabelTeleMode::Decoder);
    let snap = BabelTeleConfigSnapshot {
        agents,
        cache: BabelTeleCacheStats {
            entries: 3,
            capacity: 1024,
            hits: 10,
            misses: 4,
            evictions: 0,
        },
        options: BabelTeleOptions {
            compression_backend: BabelTeleCompressionBackend::Llm,
            llm_min_segment_tokens: 2048,
            compressor_model: Some("deepseek-v4.1-flash".into()),
            decoder_model: Some("deepseek-v4.1-flash".into()),
        },
    };
    let json = serde_json::to_value(&snap).unwrap();
    assert_eq!(json["agents"]["claude"], "direct");
    assert_eq!(json["agents"]["codex"], "decoder");
    assert_eq!(json["cache"]["entries"], 3);
    assert_eq!(json["options"]["compressionBackend"], "llm");
    assert_eq!(json["options"]["llmMinSegmentTokens"], 2048);
    let round: BabelTeleConfigSnapshot = serde_json::from_value(json).unwrap();
    assert_eq!(round, snap);

    let metrics = BabelTeleMetrics {
        mode: BabelTeleMode::Decoder,
        compression_backend: BabelTeleCompressionBackend::Llm,
        effective_mode: "decoder".into(),
        compressed: true,
        compressed_segments: 4,
        skipped_segments: 2,
        skip_reasons: vec!["latest_user_turn".into(), "role_protected".into()],
        original_estimated_tokens: 400,
        compressed_estimated_tokens: 180,
        protocol_note_estimated_tokens: 45,
        net_estimated_saved_tokens: 175,
        saved_ratio: 0.55,
        compile_duration_ms: 2,
        cache_hits: 1,
        cache_misses: 3,
        anchors_total: 12,
        anchors_preserved: 12,
        anchor_fallback_count: 0,
        compressor_executed: true,
        compressor_calls: 1,
        compressor_status: "executed".into(),
        compressor_reasoning_status: Some("disabled_param".into()),
        compressor_tokens_in: Some(150),
        compressor_tokens_out: Some(60),
        compressor_usage_quality: Some(UsageQuality::Upstream),
        compressor_duration_ms: Some(120),
        compressor_cost_estimate: Some(0.0001),
        decoder_executed: true,
        decoder_status: "executed".into(),
        decoder_reason: None,
        decoder_reasoning_status: Some("disabled_param".into()),
        decoder_tokens_in: Some(80),
        decoder_tokens_out: Some(120),
        decoder_usage_quality: Some(UsageQuality::Upstream),
        decoder_duration_ms: Some(320),
        decoder_cost_estimate: Some(0.0002),
    };
    let mjson = serde_json::to_value(&metrics).unwrap();
    assert_eq!(mjson["mode"], "decoder");
    assert_eq!(mjson["compressionBackend"], "llm");
    assert_eq!(mjson["compressorExecuted"], true);
    assert_eq!(mjson["effectiveMode"], "decoder");
    assert_eq!(mjson["decoderExecuted"], true);
    assert_eq!(mjson["decoderTokensIn"], 80);
    let mround: BabelTeleMetrics = serde_json::from_value(mjson).unwrap();
    assert_eq!(mround, metrics);
}

#[test]
fn egress_tls_contract_types_roundtrip_camel_case() {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "provider:openai".to_string(),
        EgressTlsProfileBinding {
            enabled: true,
            profile: "chrome_131".to_string(),
            custom: None,
            fallback_mode: EgressTlsFallbackMode::Compatibility,
        },
    );
    let snap = EgressTlsConfigSnapshot {
        profiles,
        available_presets: vec!["standard".into(), "chrome_131".into()],
    };
    let json = serde_json::to_value(&snap).unwrap();
    assert_eq!(
        json["profiles"]["provider:openai"]["fallbackMode"],
        "compatibility"
    );
    assert_eq!(json["availablePresets"][1], "chrome_131");
    let parsed: EgressTlsConfigSnapshot = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, snap);
}

#[test]
fn stage06_middleware_hooks_dto_serde_roundtrip() {
    let mw = MiddlewareSpec {
        id: "mw-alias".into(),
        name: "Model Alias".into(),
        kind: MiddlewareKind::ModelAlias,
        phase: MiddlewarePhase::Request,
        enabled: true,
        order: 10,
        timeout_ms: 50,
        error_policy: MiddlewareErrorPolicy::FailOpen,
        side_effects: vec!["mutate_request_model".into()],
        io_spec: "json_body -> json_body".into(),
        config: serde_json::json!({"aliases":{"gpt-fast":"gpt-4o-mini"}}),
        updated_at: Some(100.0),
    };
    let mw_j = serde_json::to_value(&mw).unwrap();
    assert_eq!(mw_j["kind"], "model_alias");
    assert_eq!(mw_j["phase"], "request");
    assert_eq!(mw_j["errorPolicy"], "fail_open");
    assert_eq!(serde_json::from_value::<MiddlewareSpec>(mw_j).unwrap(), mw);

    let hk = GatewayHookSpec {
        id: "hk-audit".into(),
        name: "Audit".into(),
        kind: HookKind::AuditLog,
        enabled: true,
        events: vec![
            GatewayHookEvent::RequestReceived,
            GatewayHookEvent::UpstreamChunk,
            GatewayHookEvent::ResponseCompleted,
        ],
        mode: HookMode::Async,
        timeout_ms: 100,
        target_url: Some("http://127.0.0.1:9999/hook".into()),
        updated_at: None,
    };
    let hk_j = serde_json::to_value(&hk).unwrap();
    assert_eq!(hk_j["kind"], "audit_log");
    assert_eq!(hk_j["mode"], "async");
    assert_eq!(serde_json::from_value::<GatewayHookSpec>(hk_j).unwrap(), hk);
}

#[test]
fn stage07_plugin_manifest_dto_serde_roundtrip() {
    let manifest = PluginManifest {
        plugin_id: "qioqio.builtin.analytics-slot".into(),
        name: "Analytics Slot".into(),
        version: "1.0.0".into(),
        description: "Usage analytics summary UI slot".into(),
        publisher: "QioQio Official".into(),
        plugin_api_version: PLUGIN_API_VERSION,
        supported_qioqio_versions: ">=0.1.0".into(),
        capabilities: vec!["usage_analytics_slot".into(), "dashboard_slot".into()],
        requested_permissions: vec!["read_usage_summary".into(), "register_ui_slot".into()],
        entrypoint: "builtin::analytics_slot".into(),
        adapter_type: "ui_slot".into(),
        config_schema: serde_json::json!({"type":"object"}),
        integrity: Some(PluginIntegrityMetadata {
            sha256: Some("a".repeat(64)),
            signed: true,
            signer: Some("QioQio Release Key".into()),
        }),
        ui_slot: Some(PluginUiSlot::TrafficAnalytics),
        update_url: None,
        homepage: None,
    };
    let mj = serde_json::to_value(&manifest).unwrap();
    assert_eq!(mj["pluginApiVersion"], PLUGIN_API_VERSION);
    assert_eq!(mj["uiSlot"], "traffic_analytics");
    assert_eq!(
        serde_json::from_value::<PluginManifest>(mj).unwrap(),
        manifest
    );

    let mcp = ExternalMcpServerConfig {
        id: "ext-git".into(),
        name: "External Git MCP".into(),
        transport: "stdio".into(),
        command_or_url: "npx".into(),
        args: vec!["-y".into(), "@modelcontextprotocol/server-git".into()],
        env_keys: vec!["GIT_AUTHOR_NAME".into()],
        target_agents: vec!["claude-code".into()],
        enabled: true,
        note: Some("External config only; QioQio does not execute MCP tools".into()),
        updated_at: Some(10.0),
    };
    let mcp_j = serde_json::to_value(&mcp).unwrap();
    assert_eq!(
        serde_json::from_value::<ExternalMcpServerConfig>(mcp_j).unwrap(),
        mcp
    );
}

#[test]
fn stage08_network_compatibility_dto_serde_roundtrip() {
    let attr = ApplicationAttribution {
        app_name: "claude-code".into(),
        app_id: Some("claude".into()),
        attribution_source: AttributionFusionSource::Authoritative,
        confidence: AttributionConfidence::Authoritative,
        ja4: Some("t13d1516h2_8daaf6152771_e5627efa2ab1".into()),
        ambiguous: false,
        conflict: false,
        candidate_apps: vec![],
        explanation: Some("Verified PID + start_time".into()),
        tier: Some(AttributionTier::Verified),
        evidence: vec![AttributionEvidenceItem {
            kind: "pid_start_time".into(),
            tier: AttributionTier::Verified,
            value: "pid=4242".into(),
        }],
    };
    let a_j = serde_json::to_value(&attr).unwrap();
    assert_eq!(a_j["tier"], "verified");
    assert_eq!(
        serde_json::from_value::<ApplicationAttribution>(a_j).unwrap(),
        attr
    );

    let snap = NetworkCompatibilitySnapshot {
        contract_version: CONTRACT_VERSION,
        watchdog: WatchdogStatusSnapshot::default(),
        quic: QuicRuntimeSnapshot {
            capability: QuicCaptureCapability {
                status: "parser_ready".into(),
                parser_ready: true,
                live_capture_active: false,
                reason: "Passthrough only for HTTP/3".into(),
                fingerprint_status: Some("supported_offline_and_udp_relay".into()),
                mitm_status: Some("passthrough_only".into()),
                listen_addr: None,
            },
            packets_forwarded: 12,
            packets_captured: 2,
            non_quic_packets: 0,
            upstream_send_errors: 0,
            parse_failures: 0,
            unsupported_versions: 1,
            insufficient_key_material: 3,
            recent_observations: vec![QuicObservationRecord {
                id: "quic-1".into(),
                observed_at: 1000.0,
                peer_addr: "127.0.0.1:50000".into(),
                upstream_addr: Some("127.0.0.1:8443".into()),
                quic_version: Some("v1".into()),
                fingerprint_status: "captured".into(),
                mitm_status: "passthrough_only".into(),
                ja4: Some("q13d0204h3_aaaa_bbbb".into()),
                ja3: Some("deadbeef".into()),
                alpn: Some("h3".into()),
                sni_present: Some(true),
                detail: None,
            }],
        },
        tls: TlsCompatibilitySnapshot {
            pinning_policy: "safe_passthrough_never_bypass_pinning".into(),
            available_egress_presets: vec!["standard".into(), "observed_ingress".into()],
            egress_impersonation_modes: vec![
                "observed_ingress_hint".into(),
                "explicit_profile".into(),
            ],
            handshake_failures: vec![TlsPinningHostEvent {
                host: "pinned.example.com".into(),
                port: 443,
                app: Some("claude".into()),
                classification: "client_rejected_ca_or_pinned".into(),
                detail: "unknown ca alert".into(),
                action: "safe_passthrough_never_bypass_pinning".into(),
                observed_at: 1001.0,
            }],
        },
        upstream: UpstreamCoexistenceStatus {
            configured_upstream: "auto".into(),
            resolved_upstream: "http://127.0.0.1:7890".into(),
            current_epoch: 1,
            established_connection_migration: "not_supported_new_connections_only".into(),
            loop_guard_ports: vec![18080, 18081, 18082],
            last_probe: Some(UpstreamProbeDiagnostic {
                target: "http://127.0.0.1:7890".into(),
                ok: true,
                failure_kind: None,
                detail: "reachable".into(),
                latency_ms: Some(2),
                checked_at: 1002.0,
            }),
        },
        platform_matrix: vec![PlatformNetworkCapability {
            platform: "macos".into(),
            takeover_mechanism: "SystemConfiguration/scproxy".into(),
            process_attribution: "lsof+ps".into(),
            quic_capture_support: "udp_relay_and_quic_initial".into(),
            ca_trust_policy: "explicit_user_auth_only".into(),
            test_coverage: "verified_mock_and_loopback".into(),
            notes: "Redirector passive probe only".into(),
        }],
    };
    let s_j = serde_json::to_value(&snap).unwrap();
    assert_eq!(
        serde_json::from_value::<NetworkCompatibilitySnapshot>(s_j).unwrap(),
        snap
    );
}
