use crate::api::*;
use crate::ports::PortsConfig;

#[test]
fn runtime_status_serializes_contract_field_names() {
    let mut status = RuntimeStatus::skeleton(RuntimePhase::ServicesOnly);
    status.gateway = ComponentHealth {
        state: HealthState::Ok,
        port: 8787,
        pid: Some(100),
    };
    status.frontend = ComponentHealth {
        state: HealthState::Ok,
        port: 18080,
        pid: None,
    };
    status.socks = ComponentHealth {
        state: HealthState::Disabled,
        port: 18083,
        pid: None,
    };
    status.mitm = ComponentHealth {
        state: HealthState::Ok,
        port: 18081,
        pid: None,
    };
    status.system_proxy = SystemProxyHealth {
        state: HealthState::Down,
        services: vec!["Wi-Fi".into()],
        external_change: Some(true),
    };
    status.upstream = UpstreamHealth {
        state: HealthState::Degraded,
        url: Some("http://127.0.0.1:7890".into()),
    };
    status.internet = InternetHealth {
        state: HealthState::Ok,
    };
    status.watchdog = WatchdogHealth {
        state: HealthState::Ok,
        pid: Some(7),
    };
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["contractVersion"], 1);
    assert_eq!(json["gateway"]["port"], 8787);
    assert_eq!(json["systemProxy"]["externalChange"], true);
    assert_eq!(
        json["systemProxy"]["services"],
        serde_json::json!(["Wi-Fi"])
    );
    assert_eq!(json["phase"], "services_only");
    assert_eq!(json["internet"]["state"], "ok");
    // pid 缺席而不是 null。
    assert!(json["frontend"].get("pid").is_none());
    let round: RuntimeStatus = serde_json::from_value(json).unwrap();
    assert_eq!(round, status);
}

#[test]
fn legacy_health_keeps_checked_at_snake_case() {
    let health = LegacyHealth {
        status: LegacyHealthStatus::Ok,
        service: "qioqio-daemon".into(),
        pid: 42,
        checked_at: 1710000000.0,
        summary: HealthSummary {
            phase: Some(RuntimePhase::Active),
            ..HealthSummary::default()
        },
        contract_version: 1,
        daemon: None,
    };
    let json = serde_json::to_value(&health).unwrap();
    assert!(
        json.get("checked_at").is_some(),
        "checked_at 必须是 snake_case"
    );
    assert!(json.get("checkedAt").is_none());
    assert_eq!(json["contractVersion"], 1);
}

#[test]
fn strategy_tagged_serialization() {
    let route = Strategy::Route {
        model: "mock-strong".into(),
        provider: "mock".into(),
        fallback_provider: Some("backup".into()),
    };
    let json = serde_json::to_value(&route).unwrap();
    assert_eq!(json["kind"], "route");
    assert_eq!(json["model"], "mock-strong");
    assert_eq!(json["fallbackProvider"], "backup");
    let keep = serde_json::to_value(Strategy::Keep).unwrap();
    assert_eq!(keep, serde_json::json!({"kind": "keep"}));
    let parsed: Strategy =
        serde_json::from_value(serde_json::json!({"kind": "passthrough"})).unwrap();
    assert_eq!(parsed, Strategy::Passthrough);
}

#[test]
fn rule_action_rejects_inherit() {
    // inherit 只是 UI 态：RuleAction 词表里没有它，反序列化必须失败。
    let parsed = serde_json::from_value::<RuleAction>(serde_json::json!({"kind": "inherit"}));
    assert!(parsed.is_err());
}

#[test]
fn dry_run_response_shape_matches_contract() {
    let decision = PolicyDecision {
        decision: "route".into(),
        strategy: Strategy::Route {
            model: "mock-strong".into(),
            provider: "mock".into(),
            fallback_provider: None,
        },
        reason: "rule:dry".into(),
        phase: PolicyPhase::Request,
        selected_rule_id: Some("dry".into()),
        rule_name: Some("dry".into()),
        endpoint_id: Some("openai-responses".into()),
        adapter: Some("openai_responses".into()),
        original_model: Some("gpt-5".into()),
        actual_model: Some("mock-strong".into()),
        provider: Some("mock".into()),
        fallback_provider: None,
        fallback: None,
        request_modified: true,
        app_policy_legacy: "inherit".into(),
        detail: String::new(),
        trace: vec![TraceStep {
            rule_id: "dry".into(),
            name: "dry".into(),
            matched: true,
            note: "matched".into(),
        }],
        routing_explanation: None,
    };
    let response = DryRunResponse {
        primary: decision.clone(),
        phases: DryRunPhases {
            pre_tls: decision.clone(),
            request: decision,
        },
    };
    let json = serde_json::to_value(&response).unwrap();
    assert_eq!(json["decision"], "route");
    assert_eq!(json["strategy"]["kind"], "route");
    assert_eq!(json["phase"], "request");
    assert_eq!(json["endpointId"], "openai-responses");
    assert_eq!(json["trace"][0]["ruleId"], "dry");
    assert_eq!(json["phases"]["pre_tls"]["decision"], "route");
}

#[test]
fn runtime_event_type_strings_are_dotted() {
    assert_eq!(RuntimeEventType::RequestStarted.as_str(), "request.started");
    assert_eq!(
        RuntimeEventType::ProxyExternalChange.as_str(),
        "proxy.external_change"
    );
    let parsed: RuntimeEventType =
        serde_json::from_value(serde_json::json!("proxy.external_change")).unwrap();
    assert_eq!(parsed, RuntimeEventType::ProxyExternalChange);
}

#[test]
fn runtime_event_keeps_unknown_type_string() {
    let event = RuntimeEvent {
        id: "evt-1".into(),
        at: 1,
        r#type: "future.thing".into(),
        source: RuntimeEventSource::Control,
        launch_session_id: None,
        request_id: None,
        agent_id: None,
        evidence: None,
        observation: RuntimeEventObservation::Observed,
        confidence: None,
        scope: RuntimeEventScope::System,
        payload: None,
    };
    let round: RuntimeEvent =
        serde_json::from_value(serde_json::to_value(&event).unwrap()).unwrap();
    assert_eq!(round.r#type, "future.thing");
}

#[test]
fn takeover_result_dry_run_roundtrip() {
    let dry = TakeoverResult::DryRun {
        dry_run: True,
        conflicts: vec![PortConflict {
            port: 18080,
            holder: Some("another-daemon".into()),
        }],
        preview: serde_json::json!({"phase": "services_only"}),
    };
    let json = serde_json::to_value(&dry).unwrap();
    assert_eq!(json["dryRun"], true);
    assert_eq!(json["conflicts"][0]["port"], 18080);
    let parsed: TakeoverResult = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, dry);
    // dryRun=false 的形状不可反序列化（恒 true 标记）。
    assert!(
        serde_json::from_value::<TakeoverResult>(serde_json::json!({
            "dryRun": false, "conflicts": [], "preview": {}
        }))
        .is_err()
    );
}

#[test]
fn takeover_result_applied_serializes_system_proxy_camel_case() {
    // 契约/UI（schema.ts:570 `{ systemProxy; phase? }`）与
    // RuntimeStatus.systemProxy 同为 camelCase；snake_case 形状必须
    // 反序列化失败（untagged 双形状会互相吞）。
    let applied = TakeoverResult::Applied {
        system_proxy: SystemProxyHealth {
            state: HealthState::Ok,
            services: vec!["Wi-Fi".into(), "Ethernet".into()],
            external_change: None,
        },
        phase: Some(RuntimePhase::Active),
    };
    let json = serde_json::to_value(&applied).unwrap();
    assert_eq!(json["systemProxy"]["state"], "ok");
    assert_eq!(
        json["systemProxy"]["services"],
        serde_json::json!(["Wi-Fi", "Ethernet"])
    );
    assert_eq!(json["phase"], "active");
    assert!(json.get("system_proxy").is_none(), "no snake_case leak");
    let parsed: TakeoverResult = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, applied);
}

#[test]
fn config_and_settings_field_names() {
    let cfg = AppConfig {
        ports: PortsConfig::default(),
        upstream: UpstreamSetting {
            url: "http://127.0.0.1:7890".into(),
        },
        ingress: vec![IngressState {
            mode: IngressMode::SystemProxy,
            enabled: true,
            active: false,
            detail: Some("not taken over".into()),
        }],
        launch_at_login: true,
    };
    let json = serde_json::to_value(&cfg).unwrap();
    assert_eq!(json["launchAtLogin"], true);
    assert_eq!(json["ingress"][0]["mode"], "system_proxy");
    assert!(json["ingress"][0].get("detail").is_some());
    assert_eq!(json["upstream"]["url"], "http://127.0.0.1:7890");
}

#[test]
fn ports_config_field_names_align_with_schema_ts() {
    // schema.ts DEFAULT_PORTS 镜像：字段名 camelCase、launchPool 是二元数组。
    let raw = serde_json::json!({
        "frontend": 18080,
        "mitm": 18081,
        "gateway": 8787,
        "control": 18082,
        "socks": 18083,
        "launchPool": [18100, 18199],
        "upstream": "auto"
    });
    let parsed: PortsConfig = serde_json::from_value(raw).unwrap();
    assert_eq!(parsed, PortsConfig::default());
}
