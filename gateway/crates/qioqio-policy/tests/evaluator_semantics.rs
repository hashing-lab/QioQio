//! 策略语义对照测试（Python test_policy_evaluator.py / test_providers.py /
//! test_rules_api.py 语义逐条平移）：bypass/keep/route/passthrough、默认 keep、
//! 规则快照冻结、provider fallback 边界、dry-run 三方一致。

use qioqio_contract::{
    AttributionConfidence, DryRunInput, IngressMode, PolicyPhase, RuleAction, RuleMatch,
    RuleOrigin, Strategy, StrategyKind,
};
use qioqio_policy::identity::IdentitySource;
use qioqio_policy::{
    AppIdentity, BypassConfig, ChooseInput, EndpointRegistry, EvaluateInput, InMemoryKeyStore,
    KeyStoreHandle, ModelSelectionStrategy, ModelsDocument, OrderedRuleStore, PolicyError,
    PolicyEvaluator, ProviderRegistry, ProvidersDocument, RoutingRule, RulePatch, RuleUpdate,
    RulesDocument,
};

fn app() -> AppIdentity {
    AppIdentity {
        name: "agent".into(),
        executable: "/opt/agent".into(),
        source: IdentitySource::SocketAttribution,
        confidence: AttributionConfidence::BestEffort,
        ..AppIdentity::default()
    }
}

fn route_openai_rule(id: &str) -> RoutingRule {
    RoutingRule {
        id: id.into(),
        name: format!("route {id}"),
        origin: RuleOrigin::Custom,
        match_: RuleMatch {
            endpoint: Some("openai-responses".into()),
            ..RuleMatch::default()
        },
        action: RuleAction::Route {
            model: "mock-strong".into(),
            provider: "mock".into(),
            fallback_provider: None,
        },
        enabled: true,
        order: 0,
        hits24h: 0,
        last_hit_at: None,
        updated_at: None,
    }
}

fn evaluate_request(
    bypass: &BypassConfig,
    rules: &OrderedRuleStore,
    providers: Option<&ProviderRegistry>,
    original_model: &str,
) -> qioqio_contract::PolicyDecision {
    let registry = EndpointRegistry::builtin();
    let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
    let evaluator = PolicyEvaluator::new(bypass, rules, providers);
    let a = app();
    let mut input = EvaluateInput::request(
        &a,
        "api.openai.com",
        443,
        m.as_ref(),
        "POST",
        "/v1/responses",
        original_model,
        IngressMode::SystemProxy,
    );
    // 请求开始时冻结快照（数据面路径）。
    let frozen = evaluator.freeze(1710000000.0);
    input = input.with_frozen(&frozen);
    evaluator.evaluate(&input)
}

/* ---------------- bypass / keep / route / passthrough ---------------- */

#[test]
fn keep_route_passthrough_bypass_matrix() {
    let bypass = BypassConfig::empty();
    let rules = OrderedRuleStore::new();

    // keep（默认）。
    let keep = evaluate_request(&bypass, &rules, None, "");
    assert_eq!(keep.decision, "keep");
    assert_eq!(keep.strategy, Strategy::Keep);
    assert!(!keep.request_modified);
    assert!(keep.to_gateway());

    // route：改写 model 并记录 trace。
    let mut routed = OrderedRuleStore::new();
    routed
        .add_rule(route_openai_rule("route-openai"), 1.0)
        .unwrap();
    let route = evaluate_request(&bypass, &routed, None, "gpt-5-pro");
    assert_eq!(route.decision, "route");
    assert_eq!(route.actual_model.as_deref(), Some("mock-strong"));
    assert_eq!(route.original_model.as_deref(), Some("gpt-5-pro"));
    assert!(route.request_modified);
    assert_eq!(route.selected_rule_id.as_deref(), Some("route-openai"));

    // passthrough：规则动作。
    let mut pt_rules = OrderedRuleStore::new();
    pt_rules
        .add_rule(
            RoutingRule {
                id: "pt".into(),
                name: "Passthrough".into(),
                origin: RuleOrigin::Custom,
                match_: RuleMatch {
                    app: Some("exec:/opt/agent".into()),
                    ..RuleMatch::default()
                },
                action: RuleAction::Passthrough,
                enabled: true,
                order: 0,
                hits24h: 0,
                last_hit_at: None,
                updated_at: None,
            },
            1.0,
        )
        .unwrap();
    let passthrough = evaluate_request(&bypass, &pt_rules, None, "");
    assert_eq!(passthrough.decision, "passthrough");
    assert_eq!(passthrough.legacy_view().action, "passthrough");

    // bypass：global host。
    let bypass_doc = qioqio_policy::bypass::BypassDocument {
        version: 1,
        global_bypass_hosts: vec!["api.openai.com".into()],
        bypass_endpoints: vec![],
        applications: vec![],
    };
    let bypass_cfg = BypassConfig::from_documents(&bypass_doc, None).unwrap();
    let bypassed = evaluate_request(&bypass_cfg, &rules, None, "");
    assert_eq!(bypassed.decision, "bypass");
    assert_eq!(bypassed.strategy, Strategy::Bypass);
    assert_eq!(bypassed.trace[0].rule_id, "pre-tls:global-bypass");
    assert!(!bypassed.to_gateway());
}

#[test]
fn endpoint_bypass_path_scope() {
    // path-only bypass：pre-TLS 不生效（TLS 后才能看路径），request 生效。
    let doc = qioqio_policy::bypass::BypassDocument {
        version: 1,
        global_bypass_hosts: vec![],
        bypass_endpoints: vec![qioqio_policy::bypass::EndpointBypass {
            host: "api.openai.com".into(),
            paths: vec!["/v1/models".into()],
        }],
        applications: vec![],
    };
    let bypass = BypassConfig::from_documents(&doc, None).unwrap();
    let rules = OrderedRuleStore::new();
    let registry = EndpointRegistry::builtin();
    let evaluator = PolicyEvaluator::new(&bypass, &rules, None);
    let a = app();

    let pre = evaluator.evaluate(&EvaluateInput::connect(
        &a,
        "api.openai.com",
        443,
        registry.host_match("api.openai.com", 443),
        IngressMode::SystemProxy,
    ));
    assert_eq!(pre.decision, "keep", "path-only bypass 不在 pre-TLS 生效");

    let m = registry.match_request("api.openai.com", 443, "GET", "/v1/models", false);
    let hit = evaluator.evaluate(&EvaluateInput::request(
        &a,
        "api.openai.com",
        443,
        m.as_ref(),
        "GET",
        "/v1/models",
        "",
        IngressMode::SystemProxy,
    ));
    assert_eq!(hit.decision, "bypass");
    assert_eq!(hit.reason, "endpoint_bypass");
}

/* ---------------- 默认 keep（首次接触） ---------------- */

#[test]
fn miss_falls_back_to_default_keep() {
    let bypass = BypassConfig::empty();
    let rules = OrderedRuleStore::new();
    let registry = EndpointRegistry::builtin();
    let evaluator = PolicyEvaluator::new(&bypass, &rules, None);
    let a = app();

    // 已知 endpoint，无规则命中 → default keep。
    let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
    let decision = evaluator.evaluate(&EvaluateInput::request(
        &a,
        "api.openai.com",
        443,
        m.as_ref(),
        "POST",
        "/v1/responses",
        "",
        IngressMode::SystemProxy,
    ));
    assert_eq!(decision.decision, "keep");
    assert_eq!(decision.selected_rule_id.as_deref(), Some("default"));
    assert_eq!(decision.reason, "known_endpoint");
    let trace_ids: Vec<&str> = decision.trace.iter().map(|t| t.rule_id.as_str()).collect();
    assert_eq!(trace_ids.last().copied(), Some("default"));
    assert!(decision.trace.last().unwrap().matched);

    // 未配置默认动作时恒 keep（OrderedRuleStore::new 的 defaultAction=keep）。
    assert_eq!(rules.default_action().kind(), StrategyKind::Keep);
}

#[test]
fn custom_default_action_changes_fallback() {
    // 用户把 default 动作配置为 passthrough：未命中按配置走。
    let doc: RulesDocument = serde_json::from_str(
        r#"{"version": 1, "defaultAction": {"kind": "passthrough"}, "rules": []}"#,
    )
    .unwrap();
    let rules = OrderedRuleStore::from_document(&doc).unwrap();
    let bypass = BypassConfig::empty();
    let decision = evaluate_request(&bypass, &rules, None, "");
    assert_eq!(decision.decision, "passthrough");
    assert_eq!(decision.selected_rule_id.as_deref(), Some("default"));
}

/* ---------------- 规则快照（freeze） ---------------- */

#[test]
fn frozen_snapshot_isolated_from_later_edits() {
    let bypass = BypassConfig::empty();
    let mut rules = OrderedRuleStore::new();
    let registry = EndpointRegistry::builtin();
    let frozen = rules.freeze(1.0);
    let a = app();
    let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
    let input = EvaluateInput::request(
        &a,
        "api.openai.com",
        443,
        m.as_ref(),
        "POST",
        "/v1/responses",
        "",
        IngressMode::SystemProxy,
    )
    .with_frozen(&frozen);

    let before = PolicyEvaluator::new(&bypass, &rules, None).evaluate(&input);
    assert_eq!(before.decision, "keep");

    rules.add_rule(route_openai_rule("late"), 2.0).unwrap();

    // 同一快照不受影响。
    let same_snapshot = PolicyEvaluator::new(&bypass, &rules, None).evaluate(&input);
    assert_eq!(same_snapshot.decision, "keep");
    assert!(same_snapshot.trace.iter().all(|t| t.rule_id != "late"));
    // 新请求（无快照）取到新规则。
    let fresh_input = EvaluateInput::request(
        &a,
        "api.openai.com",
        443,
        m.as_ref(),
        "POST",
        "/v1/responses",
        "",
        IngressMode::SystemProxy,
    );
    let fresh = PolicyEvaluator::new(&bypass, &rules, None).evaluate(&fresh_input);
    assert_eq!(fresh.decision, "route");
    assert_eq!(fresh.selected_rule_id.as_deref(), Some("late"));
    assert_eq!(fresh.actual_model.as_deref(), Some("mock-strong"));
}

/* ---------------- provider fallback 边界（只允许提交上游前） ---------------- */

fn providers_from(list: &[(&str, &str, bool)]) -> ProviderRegistry {
    let doc: ProvidersDocument = serde_json::from_value(serde_json::json!({
        "version": 1,
        "providers": list.iter().map(|(id, health, enabled)| serde_json::json!({
            "id": id, "name": id, "baseUrl": format!("https://{id}.example"),
            "protocol": "openai-chat", "health": health, "enabled": enabled
        })).collect::<Vec<_>>()
    }))
    .unwrap();
    ProviderRegistry::from_document(&doc).unwrap()
}

fn fallback_rule(provider: &str, fallback: &str) -> RoutingRule {
    RoutingRule {
        id: "rf".into(),
        name: "route with fallback".into(),
        origin: RuleOrigin::Custom,
        match_: RuleMatch::default(),
        action: RuleAction::Route {
            model: "mock-strong".into(),
            provider: provider.into(),
            fallback_provider: if fallback.is_empty() {
                None
            } else {
                Some(fallback.into())
            },
        },
        enabled: true,
        order: 0,
        hits24h: 0,
        last_hit_at: None,
        updated_at: None,
    }
}

#[test]
fn fallback_boundary_matrix() {
    let bypass = BypassConfig::empty();
    let registry = EndpointRegistry::builtin();
    let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
    let a = app();

    // 1. primary 可用：直接用，无 fallback 记录。
    let mut rules = OrderedRuleStore::new();
    rules.add_rule(fallback_rule("healthy", ""), 1.0).unwrap();
    let providers = providers_from(&[("healthy", "ok", true)]);
    let decision =
        PolicyEvaluator::new(&bypass, &rules, Some(&providers)).evaluate(&EvaluateInput::request(
            &a,
            "api.openai.com",
            443,
            m.as_ref(),
            "POST",
            "/v1/responses",
            "",
            IngressMode::SystemProxy,
        ));
    assert_eq!(decision.decision, "route");
    assert_eq!(decision.provider.as_deref(), Some("healthy"));
    assert!(decision.fallback.is_none());

    // 2. primary down + 健康 fallback：用 fallback 并记录。
    let mut rules = OrderedRuleStore::new();
    rules
        .add_rule(fallback_rule("down", "backup"), 1.0)
        .unwrap();
    let providers = providers_from(&[("down", "down", true), ("backup", "ok", true)]);
    let decision =
        PolicyEvaluator::new(&bypass, &rules, Some(&providers)).evaluate(&EvaluateInput::request(
            &a,
            "api.openai.com",
            443,
            m.as_ref(),
            "POST",
            "/v1/responses",
            "",
            IngressMode::SystemProxy,
        ));
    assert_eq!(decision.decision, "route");
    assert_eq!(decision.provider.as_deref(), Some("backup"));
    assert_eq!(
        decision
            .fallback
            .as_ref()
            .map(|f| (f.from.as_str(), f.to.as_str(), f.reason.as_str())),
        Some(("down", "backup", "provider_unavailable:down"))
    );
    assert_eq!(decision.fallback_provider.as_deref(), Some("backup"));

    // 3. primary down + 无 fallback → 降级 keep（观察不改写）。
    let mut rules = OrderedRuleStore::new();
    rules.add_rule(fallback_rule("down", ""), 1.0).unwrap();
    let providers = providers_from(&[("down", "down", true)]);
    let decision =
        PolicyEvaluator::new(&bypass, &rules, Some(&providers)).evaluate(&EvaluateInput::request(
            &a,
            "api.openai.com",
            443,
            m.as_ref(),
            "POST",
            "/v1/responses",
            "gpt-4o",
            IngressMode::SystemProxy,
        ));
    assert_eq!(decision.decision, "keep");
    assert_eq!(
        decision.strategy,
        Strategy::Route {
            model: "mock-strong".into(),
            provider: "down".into(),
            fallback_provider: None,
        }
    );
    assert_eq!(decision.actual_model.as_deref(), Some("gpt-4o"));
    assert!(!decision.request_modified);
    assert_eq!(
        decision.detail,
        "provider_unavailable_no_fallback_degraded_to_keep"
    );

    // 4. fallback 也 down → 降级 keep。
    let mut rules = OrderedRuleStore::new();
    rules
        .add_rule(fallback_rule("down", "backup-down"), 1.0)
        .unwrap();
    let providers = providers_from(&[("down", "down", true), ("backup-down", "down", true)]);
    let decision =
        PolicyEvaluator::new(&bypass, &rules, Some(&providers)).evaluate(&EvaluateInput::request(
            &a,
            "api.openai.com",
            443,
            m.as_ref(),
            "POST",
            "/v1/responses",
            "",
            IngressMode::SystemProxy,
        ));
    assert_eq!(decision.decision, "keep");

    // 5. 未知 primary → 降级 keep（无安全自动选择）。
    let mut rules = OrderedRuleStore::new();
    rules.add_rule(fallback_rule("ghost", ""), 1.0).unwrap();
    let providers = providers_from(&[]);
    let decision =
        PolicyEvaluator::new(&bypass, &rules, Some(&providers)).evaluate(&EvaluateInput::request(
            &a,
            "api.openai.com",
            443,
            m.as_ref(),
            "POST",
            "/v1/responses",
            "",
            IngressMode::SystemProxy,
        ));
    assert_eq!(decision.decision, "keep");

    // 6. enabled=false 的 provider 不可用（与 dry-run 数据面一致）。
    let mut rules = OrderedRuleStore::new();
    rules.add_rule(fallback_rule("disabled", ""), 1.0).unwrap();
    let providers = providers_from(&[("disabled", "ok", false)]);
    let decision =
        PolicyEvaluator::new(&bypass, &rules, Some(&providers)).evaluate(&EvaluateInput::request(
            &a,
            "api.openai.com",
            443,
            m.as_ref(),
            "POST",
            "/v1/responses",
            "",
            IngressMode::SystemProxy,
        ));
    assert_eq!(decision.decision, "keep");

    // 7. 无 providers 接线：route 原样保留（bare evaluator 语义，
    // test_dry_run_provider_fallback_matches_data_plane 钉住的分歧）。
    let mut rules = OrderedRuleStore::new();
    rules.add_rule(fallback_rule("down", ""), 1.0).unwrap();
    let decision = PolicyEvaluator::new(&bypass, &rules, None).evaluate(&EvaluateInput::request(
        &a,
        "api.openai.com",
        443,
        m.as_ref(),
        "POST",
        "/v1/responses",
        "",
        IngressMode::SystemProxy,
    ));
    assert_eq!(decision.decision, "route");
}

/* ---------------- dry-run：三方一致 ---------------- */

#[test]
fn dry_run_pre_tls_request_and_data_plane_agree() {
    let bypass = BypassConfig::empty();
    let mut rules = OrderedRuleStore::new();
    rules
        .add_rule(
            RoutingRule {
                id: "dry".into(),
                name: "dry".into(),
                origin: RuleOrigin::Custom,
                match_: RuleMatch {
                    endpoint: Some("openai-responses".into()),
                    ..RuleMatch::default()
                },
                action: RuleAction::Keep,
                enabled: true,
                order: 0,
                hits24h: 0,
                last_hit_at: None,
                updated_at: None,
            },
            1.0,
        )
        .unwrap();
    let registry = EndpointRegistry::builtin();
    let evaluator = PolicyEvaluator::new(&bypass, &rules, None);

    // dry-run。
    let input = DryRunInput {
        app_stable_key: Some("exec:/opt/agent".into()),
        host: "api.openai.com".into(),
        port: 443,
        path: Some("/v1/responses".into()),
        method: Some("POST".into()),
        ingress_mode: IngressMode::SystemProxy,
    };
    let dry = evaluator.dry_run(&registry, &input, "", false);
    assert_eq!(dry.primary.decision, "keep");
    assert_eq!(dry.primary.selected_rule_id.as_deref(), Some("dry"));
    assert_eq!(dry.phases.pre_tls.decision, "keep");
    assert_eq!(dry.phases.request.decision, "keep");

    // 数据面（冻结快照）同输入同决策。
    let frozen = evaluator.freeze(1.0);
    let a = app_from_key("exec:/opt/agent");
    let m = registry.match_request("api.openai.com", 443, "POST", "/v1/responses", false);
    let data_plane = evaluator.evaluate(
        &EvaluateInput::request(
            &a,
            "api.openai.com",
            443,
            m.as_ref(),
            "POST",
            "/v1/responses",
            "",
            IngressMode::SystemProxy,
        )
        .with_frozen(&frozen),
    );
    assert_eq!(data_plane.decision, dry.phases.request.decision);
    assert_eq!(
        data_plane.selected_rule_id,
        dry.phases.request.selected_rule_id
    );

    // unknown host：两阶段都 passthrough。
    let unknown = DryRunInput {
        app_stable_key: None,
        host: "github.com".into(),
        port: 443,
        path: None,
        method: None,
        ingress_mode: IngressMode::SystemProxy,
    };
    let dry = evaluator.dry_run(&registry, &unknown, "", false);
    assert_eq!(dry.primary.decision, "passthrough");
    assert_eq!(dry.primary.phase, PolicyPhase::PreTls);
}

fn app_from_key(key: &str) -> AppIdentity {
    qioqio_policy::app_from_stable_key(key, "unknown")
}

/* ---------------- agent 策略 upsert / inherit ---------------- */

#[test]
fn application_strategy_upsert_inherit_lifecycle() {
    let bypass = BypassConfig::empty();
    let mut rules = OrderedRuleStore::new();
    let key = "signing:com.example.agent";
    rules
        .upsert_agent_rule(
            key,
            RuleAction::Route {
                model: "mock-strong".into(),
                provider: String::new(),
                fallback_provider: None,
            },
            1.0,
        )
        .unwrap();
    let rule = rules.agent_rule(key).unwrap();
    assert_eq!(rule.origin, RuleOrigin::Agent);
    assert_eq!(
        bypass.application_strategy(&app_from_key(key), &rules),
        StrategyKind::Route
    );

    // inherit 删除 agent 规则（ARCH §6）。
    let patch = RulePatch {
        action: Some(Strategy::Inherit),
        ..RulePatch::default()
    };
    match rules
        .update_rule(&qioqio_policy::identity::agent_rule_id(key), &patch, 2.0)
        .unwrap()
    {
        RuleUpdate::Deleted(removed) => assert_eq!(removed.origin, RuleOrigin::Agent),
        other => panic!("expected deletion, got {other:?}"),
    }
    assert!(rules.agent_rule(key).is_none());
    assert_eq!(
        bypass.application_strategy(&app_from_key(key), &rules),
        StrategyKind::Inherit
    );
}

#[test]
fn stable_key_validation_gates_rules() {
    let mut rules = OrderedRuleStore::new();
    assert!(matches!(
        rules.upsert_agent_rule("pid:42:0", RuleAction::Keep, 1.0),
        Err(PolicyError::InvalidStableKey(_))
    ));
    assert!(matches!(
        rules.upsert_agent_rule("unknown", RuleAction::Keep, 1.0),
        Err(PolicyError::InvalidStableKey(_))
    ));
}

/* ---------------- keychain metadata via keystore handle ---------------- */

#[test]
fn provider_key_metadata_flows_through_keystore() {
    let doc: ProvidersDocument = serde_json::from_str(
        r#"{"version":1,"providers":[{"id":"prov","name":"P","baseUrl":"https://x.example","protocol":"openai-chat"}]}"#,
    )
    .unwrap();
    let store = InMemoryKeyStore::new();
    let registry = ProviderRegistry::from_document(&doc)
        .unwrap()
        .with_keystore(KeyStoreHandle::new(std::sync::Arc::new(store.clone())));
    assert!(!registry.key_stored("prov"));
    // 密钥材料留在调用方；本 crate 只经 KeyStore 元数据接口记录"已存储"。
    store.set_key("prov", 1710000000.0);
    assert!(registry.key_stored("prov"));
    let meta = registry.get("prov").unwrap();
    let canonical = registry.to_contract(meta);
    assert_eq!(canonical.key_updated_at, Some(1710000000.0));
    store.delete_key("prov");
    assert!(!registry.key_stored("prov"));
}

/* ---------------- 模型选择（Python test_model_selection.py 平移） ---------------- */

#[test]
fn model_selection_invalid_write_rejected() {
    let raw = serde_json::json!({"default": {"model": "gpt-5-real"}});
    assert!(matches!(
        ModelsDocument::validate_for_write(&raw),
        Err(PolicyError::UnsupportedModel(_))
    ));
}

#[test]
fn model_selection_default_and_endpoint() {
    let mut s = ModelSelectionStrategy::builtin();
    assert_eq!(
        s.choose(&ChooseInput {
            endpoint_id: "unknown",
            ..ChooseInput::default()
        })
        .model,
        "mock-fast"
    );
    assert_eq!(
        s.choose(&ChooseInput {
            endpoint_id: "openai-responses",
            ..ChooseInput::default()
        })
        .model,
        "mock-strong"
    );
}

#[test]
fn model_selection_session_stickiness() {
    let mut s = ModelSelectionStrategy::builtin();
    let first = s.choose(&ChooseInput {
        endpoint_id: "unknown",
        session_id: "s1",
        ..ChooseInput::default()
    });
    assert_eq!(first.source, qioqio_policy::SelectionSource::Default);
    let second = s.choose(&ChooseInput {
        endpoint_id: "openai-responses",
        session_id: "s1",
        ..ChooseInput::default()
    });
    assert_eq!(second.source, qioqio_policy::SelectionSource::Session);
    assert_eq!(second.model, first.model);
    // 不同会话不受影响。
    let other = s.choose(&ChooseInput {
        endpoint_id: "openai-responses",
        session_id: "s2",
        ..ChooseInput::default()
    });
    assert_eq!(other.source, qioqio_policy::SelectionSource::Endpoint);
    assert_eq!(other.model, "mock-strong");
}
