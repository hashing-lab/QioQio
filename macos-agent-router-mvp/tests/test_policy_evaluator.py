"""Stage 4: canonical PolicyEvaluator semantics (task book §A/§C/§H).

Covers the five-strategy vocabulary, ordered rules + trace, rule freezing at
request start, legacy vocabulary read-compat, dry-run consistency between
pre_tls and request phases, and the endpoint-first guarantees:
unknown app + known endpoint -> gateway; known agent + ordinary host ->
passthrough.
"""

import json
import time

from router.endpoints import DEFAULT_DATA, EndpointRegistry
from router.policy import (
    CANONICAL_DECISIONS,
    AppIdentity,
    BypassPolicy,
    OrderedRuleStore,
    PolicyEvaluator,
    RuleAction,
    RuleMatch,
    RoutingRule,
    app_from_stable_key,
)


def app(**kwargs):
    base = dict(name="agent", executable="/opt/agent", source="socket_attribution", confidence="best_effort")
    base.update(kwargs)
    return AppIdentity(**base)


def registry():
    return EndpointRegistry(data=DEFAULT_DATA)


def make_policy(tmp_path, policy_data=None, rules=None):
    policy = BypassPolicy(
        data=policy_data or {},
        overrides_path=tmp_path / "overrides.json",
        rules=OrderedRuleStore(path=tmp_path / "rules.json", data=rules),
    )
    return policy


def evaluate_request(policy, reg, host="api.openai.com", path="/v1/responses", **kwargs):
    match = kwargs.pop("match", None) or reg.match(host, 443, "POST", path)
    evaluator = PolicyEvaluator(policy, rules=policy.rules_store, registry=reg)
    return evaluator.evaluate(
        app=kwargs.pop("app", app()),
        host=host,
        port=443,
        phase="request",
        match=match,
        method="POST",
        path=path,
        **kwargs,
    )


# -- five-strategy semantics --------------------------------------------------


def test_default_decision_is_keep(tmp_path):
    policy = make_policy(tmp_path)
    decision = evaluate_request(policy, registry())
    assert decision.decision == "keep"
    assert decision.strategy == "keep"
    assert decision.selected_rule_id == "default"
    assert decision.request_modified is False
    # legacy view: keep still enters the gateway
    assert decision.legacy_view().action == "gateway"
    assert decision.legacy_view().reason == "known_endpoint"


def test_route_rule_rewrites_model_and_records_trace(tmp_path):
    policy = make_policy(tmp_path)
    policy.rules_store.add_rule(
        RoutingRule(
            id="route-openai",
            name="Route OpenAI to mock-strong",
            origin="custom",
            match=RuleMatch(endpoint="openai-responses"),
            action=RuleAction(kind="route", model="mock-strong", provider="mock"),
        )
    )
    decision = evaluate_request(policy, registry())
    assert decision.decision == "route"
    assert decision.selected_rule_id == "route-openai"
    assert decision.actual_model == "mock-strong"
    assert decision.request_modified is True
    ids = [entry.rule_id for entry in decision.trace]
    assert ids == ["route-openai", "default"]
    matched_entry = decision.trace[0]
    assert matched_entry.matched is True
    # The default rule is recorded but did not apply (higher rule matched).
    assert decision.trace[1].matched is False and decision.trace[1].rule_id == "default"


def test_keep_rule_preserves_original_model(tmp_path):
    policy = make_policy(tmp_path)
    policy.rules_store.add_rule(
        RoutingRule(
            id="observe",
            name="Observe only",
            origin="custom",
            match=RuleMatch(),
            action=RuleAction(kind="keep"),
        )
    )
    decision = evaluate_request(policy, registry(), original_model="claude-3-5-sonnet")
    assert decision.decision == "keep"
    assert decision.original_model == "claude-3-5-sonnet"
    assert decision.actual_model == "claude-3-5-sonnet"
    assert decision.request_modified is False


def test_passthrough_rule_keeps_connection_on_control_chain(tmp_path):
    policy = make_policy(tmp_path)
    policy.rules_store.add_rule(
        RoutingRule(
            id="pt",
            name="Passthrough",
            origin="custom",
            match=RuleMatch(app="exec:/opt/agent"),
            action=RuleAction(kind="passthrough"),
        )
    )
    decision = evaluate_request(policy, registry())
    assert decision.decision == "passthrough"
    assert decision.request_modified is False
    assert decision.legacy_view().action == "passthrough"


def test_bypass_strategy_at_entry_layer(tmp_path):
    policy = make_policy(tmp_path, policy_data={"global_bypass_hosts": ["api.openai.com"]})
    decision = evaluate_request(policy, registry())
    assert decision.decision == "bypass"
    assert decision.strategy == "bypass"
    assert decision.trace[0].rule_id == "pre-tls:global-bypass"
    assert decision.legacy_view().action == "passthrough"


def test_inherit_is_never_a_data_plane_decision(tmp_path):
    policy = make_policy(tmp_path)
    decision = evaluate_request(policy, registry())
    assert decision.decision in CANONICAL_DECISIONS
    # inherit resolves to the default rule, which is keep
    assert decision.strategy == "keep"


# -- endpoint-first guarantees ------------------------------------------------


def test_unknown_app_known_endpoint_enters_gateway(tmp_path):
    policy = make_policy(tmp_path)
    decision = evaluate_request(policy, registry(), app=app(name="mystery", executable=""))
    assert decision.to_gateway
    assert decision.decision == "keep"


def test_known_agent_ordinary_host_passthrough(tmp_path):
    policy = make_policy(tmp_path)
    reg = registry()
    evaluator = PolicyEvaluator(policy, rules=policy.rules_store, registry=reg)
    decision = evaluator.evaluate(
        app=app(name="Codex", executable="/opt/codex"),
        host="github.com",
        port=443,
        phase="request",
        match=None,
        method="GET",
        path="/openai/codex",
    )
    assert decision.decision == "passthrough"
    assert decision.reason == "unknown_endpoint"


def test_unsupported_adapter_is_safe_passthrough(tmp_path):
    policy = make_policy(tmp_path)
    decision = evaluate_request(
        policy,
        registry(),
        host="generativelanguage.googleapis.com",
        path="/v1beta/models/gemini-2.0-flash:generateContent",
    )
    match = registry().match(
        "generativelanguage.googleapis.com",
        443,
        "POST",
        "/v1beta/models/gemini-2.0-flash:generateContent",
    )
    assert match is not None and not match.supported_by_gateway
    assert decision.decision == "passthrough"
    assert decision.reason == "unsupported_adapter"


def test_pre_detected_incompatibility_passthrough_with_trace(tmp_path):
    policy = make_policy(tmp_path)
    decision = evaluate_request(policy, registry(), unsupported="unsupported_websocket_subprotocol")
    assert decision.decision == "passthrough"
    assert decision.reason == "unsupported_websocket_subprotocol"


# -- ordered rules: ordering, matching dimensions -----------------------------


def test_rule_order_and_first_match_wins(tmp_path):
    policy = make_policy(tmp_path)
    store = policy.rules_store
    second = store.add_rule(
        RoutingRule(
            id="second",
            name="second",
            origin="custom",
            match=RuleMatch(),
            action=RuleAction(kind="keep"),
        )
    )
    assert second.order == 10
    first = store.add_rule(
        RoutingRule(
            id="first",
            name="first",
            origin="custom",
            match=RuleMatch(),
            action=RuleAction(kind="keep"),
        )
    )
    assert first.order == 20
    store.reorder(["first", "second"])
    ordered = [rule.id for rule in store.ordered_rules()]
    assert ordered == ["first", "second"]


def test_model_matcher_applies_request_phase_only(tmp_path):
    policy = make_policy(tmp_path)
    policy.rules_store.add_rule(
        RoutingRule(
            id="route-gpt5",
            name="Route gpt-5",
            origin="custom",
            match=RuleMatch(model="gpt-5*"),
            action=RuleAction(kind="route", model="mock-strong"),
        )
    )
    reg = registry()
    evaluator = PolicyEvaluator(policy, rules=policy.rules_store, registry=reg)
    hit = evaluator.evaluate(
        app=app(),
        host="api.openai.com",
        port=443,
        phase="request",
        match=reg.match("api.openai.com", 443, "POST", "/v1/responses"),
        method="POST",
        path="/v1/responses",
        original_model="gpt-5-pro",
    )
    assert hit.decision == "route" and hit.selected_rule_id == "route-gpt5"
    miss = evaluator.evaluate(
        app=app(),
        host="api.openai.com",
        port=443,
        phase="request",
        match=reg.match("api.openai.com", 443, "POST", "/v1/responses"),
        method="POST",
        path="/v1/responses",
        original_model="claude-3",
    )
    assert miss.decision == "keep" and miss.selected_rule_id == "default"
    pre = evaluator.evaluate(
        app=app(),
        host="api.openai.com",
        port=443,
        phase="pre_tls",
        endpoint_rule=reg.host_match("api.openai.com", 443),
    )
    assert pre.decision == "keep"
    notes = [entry.note for entry in pre.trace if entry.rule_id == "route-gpt5"]
    assert any("after TLS" in note for note in notes)


def test_agent_rule_upsert_and_inherit_delete(tmp_path):
    policy = make_policy(tmp_path)
    key = "signing:com.example.agent"
    policy.set_application_strategy(key, {"kind": "route", "model": "mock-strong"})
    rule = policy.rules_store.agent_rule(key)
    assert rule is not None and rule.origin == "agent"
    assert policy.application_strategy(key) == "route"
    # inherit deletes the agent rule (ARCH §6)
    removed = policy.set_application_strategy(key, {"kind": "inherit"})
    assert removed is not None and removed.origin == "agent"
    assert policy.rules_store.agent_rule(key) is None
    assert policy.application_strategy(key) == "inherit"


def test_disabled_rules_are_skipped_with_trace(tmp_path):
    policy = make_policy(tmp_path)
    policy.rules_store.add_rule(
        RoutingRule(
            id="off",
            name="disabled rule",
            origin="custom",
            match=RuleMatch(),
            action=RuleAction(kind="route", model="mock-strong"),
            enabled=False,
        )
    )
    decision = evaluate_request(policy, registry())
    assert decision.decision == "keep"
    entry = next(item for item in decision.trace if item.rule_id == "off")
    assert entry.matched is False and "disabled" in entry.note


# -- freeze semantics ----------------------------------------------------------


def test_rules_frozen_at_request_start(tmp_path):
    policy = make_policy(tmp_path)
    evaluator = PolicyEvaluator(policy, rules=policy.rules_store, registry=registry())
    reg = registry()
    frozen = evaluator.freeze()
    assert frozen.default_action.kind == "keep"

    def run(snapshot):
        return evaluator.evaluate(
            app=app(),
            host="api.openai.com",
            port=443,
            phase="request",
            match=reg.match("api.openai.com", 443, "POST", "/v1/responses"),
            method="POST",
            path="/v1/responses",
            frozen=snapshot,
        )

    before = run(frozen)
    assert before.decision == "keep"
    # A rule edit lands after the request started:
    policy.rules_store.add_rule(
        RoutingRule(
            id="late",
            name="late rule",
            origin="custom",
            match=RuleMatch(),
            action=RuleAction(kind="route", model="mock-strong"),
        )
    )
    after_same_snapshot = run(frozen)
    assert after_same_snapshot.decision == "keep"
    assert all(entry.rule_id != "late" for entry in after_same_snapshot.trace)
    # New requests (no frozen snapshot) pick up the new rule:
    fresh = evaluator.evaluate(
        app=app(),
        host="api.openai.com",
        port=443,
        phase="request",
        match=reg.match("api.openai.com", 443, "POST", "/v1/responses"),
        method="POST",
        path="/v1/responses",
    )
    assert fresh.decision == "route" and fresh.selected_rule_id == "late"


# -- legacy vocabulary read-compat ---------------------------------------------


def test_legacy_overrides_map_to_canonical(tmp_path):
    """Legacy bypass_llm: effective for launch sessions, degraded otherwise.

    Stage 6 (ARCH §5): an application-level bypass is only realizable through
    an env-controlled ingress.  A system-proxy-attributed app cannot leave
    QioQio, so the canonical decision honestly degrades to passthrough while
    the legacy view keeps its raw-tunnel action.
    """
    policy = make_policy(tmp_path)
    identity = app(signing_identifier="com.example.private")
    launch_identity = app(
        signing_identifier="com.example.private",
        source="console_launch",
        confidence="authoritative",
        launch_session_id="launch-1",
    )
    policy.set_application_policy(identity.stable_key, "bypass_llm")
    policy.set_application_policy(launch_identity.stable_key, "bypass_llm")
    evaluator = PolicyEvaluator(policy, rules=policy.rules_store, registry=registry())
    reg = registry()
    match = reg.match("api.openai.com", 443, "POST", "/v1/responses")

    # Launch-session provenance: bypass is realizable (unchanged behavior).
    decision = evaluator.evaluate(
        app=launch_identity,
        host="api.openai.com",
        port=443,
        phase="request",
        match=match,
        method="POST",
        path="/v1/responses",
    )
    assert decision.decision == "bypass"
    assert decision.reason == "application_bypass_llm"
    assert decision.legacy_view().action == "passthrough"

    # Socket-attributed provenance: degraded to passthrough with the reason.
    degraded = evaluator.evaluate(
        app=identity,
        host="api.openai.com",
        port=443,
        phase="request",
        match=match,
        method="POST",
        path="/v1/responses",
        ingress_mode="system_proxy",
    )
    assert degraded.decision == "passthrough"
    assert degraded.strategy == "bypass"
    assert degraded.reason == "application_bypass_llm_unavailable_on_ingress"
    assert degraded.legacy_view().action == "passthrough"
    assert any("not realizable" in entry.note for entry in degraded.trace)
    # legacy consumers still see the legacy word
    assert policy.application_policy(identity) == "bypass_llm"


def test_legacy_behaviors_unchanged_via_policy_api(tmp_path):
    policy = make_policy(tmp_path)
    reg = registry()
    match = reg.match("api.openai.com", 443, "POST", "/v1/responses")
    assert policy.request(app(), match, "api.openai.com", "/v1/responses", "POST").to_gateway
    assert policy.request(app(), None, "github.com", "/x", "GET").action == "passthrough"
    bypass_policy = make_policy(tmp_path, policy_data={"global_bypass_hosts": ["github.com"]})
    assert bypass_policy.pre_tls(app(), "github.com", 443, object()).action == "passthrough"
    assert bypass_policy.pre_tls(app(), "api.openai.com", 443, reg.host_match("api.openai.com", 443)).to_gateway


# -- dry-run: one evaluator, both phases ---------------------------------------


def test_dry_run_matches_data_plane_decisions(tmp_path):
    policy = make_policy(tmp_path)
    policy.rules_store.add_rule(
        RoutingRule(
            id="dry",
            name="dry route",
            origin="custom",
            match=RuleMatch(endpoint="openai-responses"),
            action=RuleAction(kind="route", model="mock-strong"),
        )
    )
    reg = registry()
    evaluator = PolicyEvaluator(policy, rules=policy.rules_store, registry=reg)
    result = evaluator.dry_run(reg, host="api.openai.com", port=443, path="/v1/responses", method="POST")
    assert result["decision"] == "route"
    assert result["phase"] == "request"
    assert result["strategy"] == {"kind": "route"}
    assert result["endpointId"] == "openai-responses"
    assert any(step["ruleId"] == "dry" and step["matched"] for step in result["trace"])
    # both-phase consistency: pre_tls and request agree on the data-plane family
    pre = result["phases"]["pre_tls"]
    request_phase = result["phases"]["request"]
    assert (pre["decision"] in ("route", "keep")) == (request_phase["decision"] in ("route", "keep"))
    assert pre["decision"] == request_phase["decision"]


def test_dry_run_pre_tls_only_input(tmp_path):
    policy = make_policy(tmp_path)
    evaluator = PolicyEvaluator(policy, rules=policy.rules_store, registry=registry())
    result = evaluator.dry_run(registry(), host="github.com", port=443)
    assert result["decision"] == "passthrough"
    assert result["phase"] == "pre_tls"


def test_app_from_stable_key_roundtrip(tmp_path):
    policy = make_policy(tmp_path)
    identity = app(signing_identifier="com.example.agent")
    policy.set_application_strategy(identity.stable_key, {"kind": "keep"})
    rebuilt = app_from_stable_key(identity.stable_key)
    assert rebuilt.stable_key == identity.stable_key
    assert policy.application_strategy(rebuilt) == "keep"


def test_frozen_snapshot_is_json_serializable(tmp_path):
    policy = make_policy(tmp_path)
    evaluator = PolicyEvaluator(policy, rules=policy.rules_store, registry=registry())
    frozen = evaluator.freeze()
    payload = json.dumps(frozen.to_dict())
    assert "defaultAction" in payload
