use crate::api::*;
use std::collections::BTreeMap;

#[test]
fn provider_config_has_no_key_material_field() {
    let provider = ProviderConfig {
        id: "mock".into(),
        name: "Mock".into(),
        base_url: "http://127.0.0.1:8787".into(),
        protocol: ProviderProtocol::OpenaiCompat,
        hosts: vec!["127.0.0.1".into()],
        key_stored: true,
        key_updated_at: Some(1710000000.0),
        local: Some(true),
        enabled: true,
        health: ProviderHealth::Ok,
        p50: None,
        err_rate: None,
        last_check_at: None,
        price: None,
        auth_type: Some("api_key".into()),
        config_source: Some("builtin".into()),
        last_error: None,
        model_limits: BTreeMap::new(),
        discovered_models: Some(vec!["mock-fast".into()]),
        created_at: None,
        updated_at: None,
    };
    let json = serde_json::to_value(&provider).unwrap();
    assert_eq!(json["baseUrl"], "http://127.0.0.1:8787");
    assert_eq!(json["keyStored"], true);
    assert_eq!(json["protocol"], "openai-compat");
    // 只有 keyStored/keyUpdatedAt，不存在任何 key 字段。
    let text = serde_json::to_string(&provider).unwrap();
    assert!(
        !text.contains("\"key\""),
        " ProviderConfig 绝不携带密钥字段: {text}"
    );
}

#[test]
fn model_entries_and_subscription_types_roundtrip() {
    let model = Model {
        id: "gpt-4o".into(),
        label: "GPT-4o".into(),
        alias: Some("4o".into()),
        context: "128k".into(),
        providers: vec!["openai".into(), "azure".into()],
        enabled: true,
        api_family: Some("openai_responses".into()),
        default_route: Some(true),
        provider_entries: Some(vec![
            ProviderModelEntry {
                provider_id: "openai".into(),
                provider_model_id: "gpt-4o".into(),
                api_family: Some("openai_responses".into()),
                context_window: Some(128_000),
                price_in_per_1m: Some(2.5),
                price_out_per_1m: Some(10.0),
                price_cache_read_per_1m: Some(1.25),
                price_source: Some("official_pricing".into()),
                price_updated_at: Some(1_795_000_000_000.0),
                price_verified: Some(true),
                capabilities: Some(ModelCapabilities {
                    streaming: Some(true),
                    tool_calling: Some(true),
                    vision: Some(true),
                    reasoning: Some(false),
                    verified: true,
                    source: Some("provider_probe".into()),
                    updated_at: Some(1_795_000_000_000.0),
                }),
                default_route: Some(true),
                enabled: true,
            },
            ProviderModelEntry {
                provider_id: "custom-compat".into(),
                provider_model_id: "openai/gpt-4o".into(),
                api_family: Some("openai_compat".into()),
                context_window: None,
                price_in_per_1m: None,
                price_out_per_1m: None,
                price_cache_read_per_1m: None,
                price_source: None,
                price_updated_at: None,
                price_verified: None,
                capabilities: None,
                default_route: Some(false),
                enabled: true,
            },
        ]),
    };
    let m_json = serde_json::to_value(&model).unwrap();
    assert_eq!(m_json["providerEntries"][0]["priceInPer1m"], 2.5);
    assert_eq!(serde_json::from_value::<Model>(m_json).unwrap(), model);

    let sub = SubscriptionAccount {
        id: "sub-1".into(),
        provider_id: "openai".into(),
        adapter_id: "openai_chatgpt".into(),
        label: "Work Codex".into(),
        enabled: true,
        availability: "available".into(),
        account_identity: Some("user@example.com".into()),
        plan_type: Some("pro".into()),
        auth_method: SubscriptionAuthMethod::OauthPkce,
        auth_status: SubscriptionAuthStatus::Active,
        expires_at: Some(1_800_000_000.0),
        available_models: vec!["gpt-5".into()],
        discovered_models: Vec::new(),
        health: ProviderHealth::Ok,
        quota: Some(SubscriptionQuota::default()),
        token_stored: true,
        last_error: None,
        last_refresh_at: None,
        last_model_discovery_at: None,
        adapter_config: BTreeMap::new(),
        oauth_authorize_url: Some("https://auth.example.com/authorize".into()),
        oauth_token_url: Some("https://auth.example.com/oauth/token".into()),
        device_auth_url: None,
        client_id: Some("cli-client".into()),
        scopes: Some(vec!["openid".into()]),
        created_at: 1_795_000_000_000.0,
        updated_at: 1_795_000_000_000.0,
    };
    let s_json = serde_json::to_value(&sub).unwrap();
    assert_eq!(s_json["authMethod"], "oauth_pkce");
    assert_eq!(s_json["quota"]["known"], false);
    assert_eq!(
        serde_json::from_value::<SubscriptionAccount>(s_json).unwrap(),
        sub
    );
}

#[test]
fn stage04_routing_dto_serde_roundtrip() {
    let group = RoutingGroup {
        id: "grp-fast".into(),
        name: "Fast Pool".into(),
        description: Some("Low latency".into()),
        enabled: true,
        strategy: RoutingStrategy::SpeedFirst,
        default_model: Some("gpt-4o-mini".into()),
        candidates: vec![RoutingCandidate {
            id: "c1".into(),
            provider_id: Some("openai".into()),
            model_id: Some("gpt-4o-mini".into()),
            subscription_account_id: None,
            nested_group_id: None,
            weight: 2,
            priority: 10,
            enabled: true,
            is_free: false,
        }],
        fallback_group_id: Some("grp-safe".into()),
        affinity_mode: AffinityMode::Auto,
        failover_policy: FailoverPolicy::default(),
        updated_at: Some(1_795_000_000_000.0),
    };
    let g_json = serde_json::to_value(&group).unwrap();
    assert_eq!(g_json["strategy"], "speed_first");
    assert_eq!(
        serde_json::from_value::<RoutingGroup>(g_json).unwrap(),
        group
    );

    let intent = IntentRouterConfig {
        enabled: true,
        classifier_provider_id: Some("openai".into()),
        classifier_model_id: Some("gpt-4o-mini".into()),
        timeout_ms: 1500,
        default_group_id: Some("grp-fast".into()),
        session_intent_persistence: false,
        minimize_input: true,
        categories: vec![IntentCategory {
            id: "code".into(),
            name: "Code".into(),
            description: "Programming tasks".into(),
            target_group_id: "grp-fast".into(),
            priority: 10,
            enabled: true,
            match_conditions: IntentMatchConditions {
                agent: Some("codex".into()),
                keywords: vec!["refactor".into()],
                ..IntentMatchConditions::default()
            },
        }],
    };
    let i_json = serde_json::to_value(&intent).unwrap();
    assert_eq!(
        serde_json::from_value::<IntentRouterConfig>(i_json).unwrap(),
        intent
    );
}

#[test]
fn stage05_affinity_failover_dto_serde_roundtrip() {
    let circuit = ProviderCircuitSnapshot {
        provider_id: "p1".into(),
        state: CircuitState::HalfOpen,
        failure_count: 2,
        last_failure_kind: Some(FailureKind::HttpRateLimited),
        cooldown_until: Some(1_795_000_030.0),
        probes_in_flight: 1,
        recovery_ramp_pct: 50,
    };
    let c_json = serde_json::to_value(&circuit).unwrap();
    assert_eq!(c_json["state"], "half_open");
    assert_eq!(c_json["lastFailureKind"], "http_rate_limited");
    assert_eq!(
        serde_json::from_value::<ProviderCircuitSnapshot>(c_json).unwrap(),
        circuit
    );

    let aff = RequestAffinityInfo {
        mode: AffinityMode::Strict,
        hit: true,
        session_key_source: SessionKeySource::ExplicitHeader,
        session_key_limitation: None,
        pinned_candidate_id: Some("c1".into()),
        switched: false,
        switch_reason: None,
    };
    let a_json = serde_json::to_value(&aff).unwrap();
    assert_eq!(a_json["mode"], "strict");
    assert_eq!(a_json["sessionKeySource"], "explicit_header");
    assert_eq!(
        serde_json::from_value::<RequestAffinityInfo>(a_json).unwrap(),
        aff
    );
}
