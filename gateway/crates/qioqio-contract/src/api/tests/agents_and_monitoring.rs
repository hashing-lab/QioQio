use crate::api::*;

#[test]
fn agent_instance_profile_and_unknown_roundtrip_camel_case() {
    let agent = Agent {
        id: "app-0123456789abcdef".into(),
        stable_key: "exec:/usr/local/bin/claude".into(),
        name: "Claude Code".into(),
        kind: AgentKind::Cli,
        path: "/usr/local/bin/claude".into(),
        bundle_id: None,
        signing_identifier: None,
        running: true,
        pids: vec![1234],
        ingress_sources: vec![IngressMode::CliWrapper],
        attribution: Attribution {
            source: AttributionSource::CliWrapper,
            confidence: AttributionConfidence::Authoritative,
        },
        pinned: true,
        hidden_from_dock: false,
        last_seen_at: Some(1_795_000_000_000.0),
        last_used_at: Some(1_795_000_000_000.0),
        strategy_override: StrategyKind::Inherit,
        endpoint: Some("api.anthropic.com".into()),
        api_path: Some("/v1/messages".into()),
        native_models: Some(vec!["claude-sonnet-4-5".into()]),
        current_model: None,
        current_model_source: None,
        active_profile_id: Some("prof-1".into()),
        config_source: Some("builtin_adapter".into()),
        config_health: Some("ok".into()),
        executable_exists: Some(true),
        install_state: Some("installed".into()),
        access_note: Some("CLI wrapper active".into()),
        instances: Some(vec![AgentInstance {
            pid: 1234,
            process_start_time: Some(1_795_000_000.0),
            parent_pid: Some(100),
            executable: "/usr/local/bin/claude".into(),
            ingress: IngressMode::CliWrapper,
            launch_session_id: Some("launch-1".into()),
            alive: true,
            last_seen_at: 1_795_000_000_000.0,
            evidence: vec!["cli_wrapper".into()],
        }]),
        observed_endpoints: Some(vec![ObservedEndpoint {
            host: "api.anthropic.com".into(),
            endpoint_id: Some("anthropic".into()),
            requests: 5,
            last_seen_at: 1_795_000_000_000.0,
        }]),
        site_url: None,
        site_domains: None,
        favicon_url: None,
        site_adapter_id: None,
        protocol_capability: None,
        mitm_authorized: None,
        capability_policy: None,
    };
    let a_json = serde_json::to_value(&agent).unwrap();
    assert_eq!(a_json["activeProfileId"], "prof-1");
    assert_eq!(a_json["instances"][0]["processStartTime"], 1_795_000_000.0);
    assert_eq!(serde_json::from_value::<Agent>(a_json).unwrap(), agent);

    let web_agent = Agent {
        id: "app-web123".into(),
        stable_key: "web:chat.deepseek.com".into(),
        name: "DeepSeek Web".into(),
        kind: AgentKind::Web,
        path: "https://chat.deepseek.com".into(),
        bundle_id: None,
        signing_identifier: None,
        running: false,
        pids: vec![],
        ingress_sources: vec![IngressMode::SystemProxy],
        attribution: Attribution {
            source: AttributionSource::SiteAdapter,
            confidence: AttributionConfidence::BestEffort,
        },
        pinned: false,
        hidden_from_dock: false,
        last_seen_at: None,
        last_used_at: None,
        strategy_override: StrategyKind::Inherit,
        endpoint: Some("chat.deepseek.com".into()),
        api_path: None,
        native_models: None,
        current_model: None,
        current_model_source: None,
        active_profile_id: None,
        config_source: Some("web_template".into()),
        config_health: Some("ok".into()),
        executable_exists: None,
        install_state: Some("web".into()),
        access_note: None,
        instances: None,
        observed_endpoints: None,
        site_url: Some("https://chat.deepseek.com".into()),
        site_domains: Some(vec!["chat.deepseek.com".into(), "api.deepseek.com".into()]),
        favicon_url: Some("https://chat.deepseek.com/favicon.ico".into()),
        site_adapter_id: Some("deepseek_web".into()),
        protocol_capability: Some(WebProtocolCapability::SiteAdapterEnhanced),
        mitm_authorized: Some(false),
        capability_policy: Some("inherit".into()),
    };
    let w_json = serde_json::to_value(&web_agent).unwrap();
    assert_eq!(w_json["kind"], "web");
    assert_eq!(w_json["attribution"]["source"], "site_adapter");
    assert_eq!(w_json["protocolCapability"], "site_adapter_enhanced");
    assert_eq!(w_json["mitmAuthorized"], false);
    assert_eq!(serde_json::from_value::<Agent>(w_json).unwrap(), web_agent);

    let profile = AgentProfile {
        id: "prof-1".into(),
        name: "Fast Claude".into(),
        agent_id: Some(agent.id.clone()),
        strategy: Strategy::Route {
            model: "claude-3-5-haiku".into(),
            provider: "anthropic".into(),
            fallback_provider: None,
        },
        description: Some("Fast tier".into()),
        created_at: 1_795_000_000_000.0,
        updated_at: 1_795_000_000_000.0,
    };
    let p_json = serde_json::to_value(&profile).unwrap();
    assert_eq!(p_json["strategy"]["kind"], "route");
    assert_eq!(
        serde_json::from_value::<AgentProfile>(p_json).unwrap(),
        profile
    );

    let unknown = UnknownProcess {
        id: "unk-1".into(),
        process: "mystery-cli".into(),
        pid: 9999,
        path: "/tmp/mystery-cli".into(),
        requests: 2,
        hosts: vec!["api.openai.com".into()],
        last_seen_at: 1_795_000_000_000,
        ignored: Some(false),
        verification_level: Some(AttributionConfidence::BestEffort),
        attribution_source: Some(AttributionSource::SocketAttribution),
        process_start_time: Some(1_795_000_000.0),
        parent_pid: Some(1),
        stable_key: Some("exec:/tmp/mystery-cli".into()),
        evidence: Some(vec!["socket_attribution".into()]),
    };
    let u_json = serde_json::to_value(&unknown).unwrap();
    assert_eq!(u_json["verificationLevel"], "best_effort");
    assert_eq!(
        serde_json::from_value::<UnknownProcess>(u_json).unwrap(),
        unknown
    );
}

#[test]
fn stage09_monitor_usage_sessions_dto_serde_roundtrip() {
    let ev = RequestTimelineEvent {
        offset_ms: 42,
        kind: "upstream.ttft".into(),
        detail: "first token emitted".into(),
    };
    let report = UsageReport {
        buckets: vec![UsageBucket {
            key: "2026-11-24".into(),
            tokens_in: 1200,
            tokens_out: 300,
            cached: 200,
            requests: 2,
            errors: 0,
            cost_estimate: Some(0.015),
            priced_requests: 1,
            unpriced_requests: 1,
            missing_usage_requests: 0,
        }],
        coverage: Some(UsageCoverageSummary {
            total_requests: 3,
            observed_usage_requests: 2,
            missing_usage_requests: 0,
            unparsed_or_passthrough_requests: 1,
            priced_requests: 1,
            unpriced_requests: 1,
            note: "1 passthrough excluded; 1 unpriced reported as Unknown".into(),
        }),
    };
    let r_j = serde_json::to_value(&report).unwrap();
    assert_eq!(serde_json::from_value::<UsageReport>(r_j).unwrap(), report);
    assert_eq!(
        serde_json::to_value(UsageGroupBy::Time).unwrap(),
        serde_json::json!("time")
    );

    let page = SessionsPage {
        sessions: vec![SessionSummary {
            session_id: "sess-launch-1".into(),
            session_source: "launch_session".into(),
            session_source_note: Some("QioQio console launch".into()),
            agent_id: Some("claude".into()),
            agent_label: "Claude Code".into(),
            providers: vec!["anthropic".into()],
            models: vec!["claude-sonnet-4".into()],
            request_count: 1,
            error_count: 0,
            tokens_in: 1200,
            tokens_out: 300,
            cached: 200,
            cost_estimate: None,
            unpriced_requests: 1,
            started_at: 1000,
            last_activity_at: 2000,
        }],
        total: 1,
    };
    let p_j = serde_json::to_value(&page).unwrap();
    assert_eq!(serde_json::from_value::<SessionsPage>(p_j).unwrap(), page);
    assert_eq!(
        serde_json::from_value::<RequestTimelineEvent>(serde_json::to_value(&ev).unwrap()).unwrap(),
        ev
    );
}

#[test]
fn observed_site_candidate_serializes_empty_arrays_explicitly() {
    let candidate = ObservedSiteCandidate {
        host: "open.bigmodel.cn".into(),
        canonical_host: "open.bigmodel.cn".into(),
        name: "open.bigmodel.cn".into(),
        site_url: "https://open.bigmodel.cn".into(),
        site_domains: Vec::new(),
        favicon_url: None,
        site_adapter_id: None,
        protocol_capability: WebProtocolCapability::ObservedTrafficOnly,
        requests: 1,
        last_seen_at: 1000.0,
        browsers: Vec::new(),
        already_registered: false,
        existing_agent_id: None,
        ignored: None,
    };
    let value = serde_json::to_value(&candidate).unwrap();
    assert_eq!(value.get("browsers"), Some(&serde_json::json!([])));
    assert_eq!(value.get("siteDomains"), Some(&serde_json::json!([])));
    assert_eq!(
        serde_json::from_value::<ObservedSiteCandidate>(value).unwrap(),
        candidate
    );
}
