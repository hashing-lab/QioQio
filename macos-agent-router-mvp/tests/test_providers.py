"""Stage 4: provider registry, Keychain metadata-only contract, safe fallback.

The real macOS Keychain is NEVER touched by this suite (unattended safety
boundary): the MacOSKeychainStore is exercised through an injected fake
runner only, and key storage uses the in-memory mock store.
"""

import json
import subprocess

import pytest

from router.model_selection import ModelSelectionStrategy
from router.policy import RuleAction
from router.providers import (
    InMemoryKeyStore,
    MacOSKeychainStore,
    Provider,
    ProviderRegistry,
    default_registry,
)


def registry(tmp_path=None, data=None, keystore=None):
    if tmp_path is None:
        return ProviderRegistry(
            data=data if data is not None else {"providers": [{"id": "mock", "name": "Mock", "baseUrl": "http://127.0.0.1:8787", "protocol": "openai-compat", "enabled": True, "health": "ok"}]},
            keystore=keystore,
        )
    path = tmp_path / "providers.json"
    path.write_text(json.dumps(data if data is not None else {"providers": []}), encoding="utf-8")
    return ProviderRegistry(path=path, keystore=keystore)


# -- registry CRUD / persistence ------------------------------------------------


def test_upsert_patch_delete_roundtrip(tmp_path):
    reg = registry(tmp_path)
    created = reg.upsert(
        {"id": "openai", "name": "OpenAI", "baseUrl": "https://api.openai.com", "protocol": "openai-chat", "hosts": ["api.openai.com"]}
    )
    assert created.id == "openai"
    reloaded = ProviderRegistry(path=reg.path)
    assert reloaded.get("openai") is not None
    patched = reloaded.patch("openai", {"health": "degraded", "enabled": False})
    assert patched.health == "degraded" and patched.enabled is False
    assert reloaded.delete("openai")
    assert not reloaded.delete("openai")
    assert reloaded.get("openai") is None


def test_invalid_protocol_and_health_rejected():
    with pytest.raises(ValueError):
        Provider.from_dict({"id": "x", "protocol": "unknown-proto"})
    with pytest.raises(ValueError):
        Provider.from_dict({"id": "x", "protocol": "openai-chat", "health": "exploded"})
    with pytest.raises(ValueError):
        Provider.from_dict({})


def test_hot_reload(tmp_path):
    path = tmp_path / "providers.json"
    path.write_text(json.dumps({"providers": []}), encoding="utf-8")
    reg = ProviderRegistry(path=path)
    assert reg.get("mock") is None
    path.write_text(
        json.dumps({"providers": [{"id": "mock", "name": "Mock", "baseUrl": "http://127.0.0.1:8787", "protocol": "openai-compat"}]}),
        encoding="utf-8",
    )
    assert reg.get("mock") is not None  # reload_if_changed on access


# -- keys: metadata only, never the secret ---------------------------------------


def test_key_never_appears_in_snapshot_or_config(tmp_path):
    secret = "sk-SUPER-secret-value-9f2"
    reg = registry(tmp_path, keystore=InMemoryKeyStore())
    reg.upsert({"id": "prov", "name": "P", "baseUrl": "https://x.example", "protocol": "openai-chat"})
    reg.set_key("prov", secret)
    snapshot_text = json.dumps(reg.snapshot())
    assert secret not in snapshot_text
    config_text = reg.path.read_text(encoding="utf-8") if reg.path.exists() else ""
    assert secret not in config_text
    assert "key" not in json.dumps(Provider.from_dict({"id": "prov", "protocol": "openai-chat"}).to_dict())
    view = reg.snapshot()["providers"][0]
    assert view["keyStored"] is True
    assert reg.delete_key("prov")
    assert reg.snapshot()["providers"][0]["keyStored"] is False


def test_set_key_requires_existing_provider():
    reg = registry(keystore=InMemoryKeyStore())
    with pytest.raises(KeyError):
        reg.set_key("ghost", "secret")


def test_keychain_store_uses_stdin_and_never_argv():
    """The real Keychain path is only exercised through a fake runner here."""

    calls: list[tuple[list[str], str]] = []

    def fake_runner(argv, input_text=""):
        calls.append((list(argv), input_text))
        return subprocess.CompletedProcess(argv, 0, "", "")

    store = MacOSKeychainStore(runner=fake_runner)
    secret = "sk-keychain-secret-77"
    store.set_key("prov", secret)
    argv, stdin = calls[0]
    assert secret not in argv
    assert stdin == secret
    assert store.has_key("prov")
    assert store.key_updated_at("prov") is None  # presence only, no invented timestamps
    assert store.delete_key("prov")


def test_keychain_failure_raises_without_echoing_secret():
    def failing_runner(argv, input_text=""):
        return subprocess.CompletedProcess(argv, 45, "", "security: item not found")

    store = MacOSKeychainStore(runner=failing_runner)
    with pytest.raises(Exception) as excinfo:
        store.set_key("prov", "sk-another-secret")
    assert "sk-another-secret" not in str(excinfo.value)


# -- route-time fallback (never retries an in-flight request) ---------------------


def route_action(provider="primary", fallback=""):
    return RuleAction(kind="route", model="mock-strong", provider=provider, fallback_provider=fallback)


def test_primary_usable_no_fallback():
    reg = registry(
        data={
            "providers": [
                {"id": "primary", "name": "P", "baseUrl": "https://p", "protocol": "openai-chat", "health": "ok"}
            ]
        }
    )
    target = reg.resolve_route(route_action("primary"))
    assert target.provider == "primary" and target.fallback is None


def test_primary_down_with_healthy_fallback(tmp_path):
    reg = registry(
        data={
            "providers": [
                {"id": "primary", "name": "P", "baseUrl": "https://p", "protocol": "openai-chat", "health": "down"},
                {"id": "backup", "name": "B", "baseUrl": "https://b", "protocol": "openai-chat", "health": "ok"},
            ]
        }
    )
    target = reg.resolve_route(route_action("primary", fallback="backup"))
    assert target.provider == "backup"
    assert target.fallback == {"from": "primary", "to": "backup", "reason": "provider_unavailable:down"}


def test_primary_down_no_fallback_returns_none_keeps(tmp_path):
    reg = registry(
        data={"providers": [{"id": "primary", "name": "P", "baseUrl": "https://p", "protocol": "openai-chat", "health": "down"}]}
    )
    assert reg.resolve_route(route_action("primary")) is None


def test_down_fallback_not_used():
    reg = registry(
        data={
            "providers": [
                {"id": "primary", "name": "P", "baseUrl": "https://p", "protocol": "openai-chat", "health": "down"},
                {"id": "backup", "name": "B", "baseUrl": "https://b", "protocol": "openai-chat", "health": "down"},
            ]
        }
    )
    assert reg.resolve_route(route_action("primary", fallback="backup")) is None


def test_unknown_primary_provider_returns_none():
    reg = registry(data={"providers": []})
    assert reg.resolve_route(route_action("ghost")) is None


def test_evaluator_degrades_route_to_keep_without_provider():
    from router.endpoints import DEFAULT_DATA, EndpointRegistry
    from router.policy import AppIdentity, OrderedRuleStore, PolicyEvaluator, RoutingRule, RuleMatch
    from router.providers import ProviderRegistry as R

    reg = EndpointRegistry(data=DEFAULT_DATA)
    providers = R(
        data={"providers": [{"id": "down", "name": "D", "baseUrl": "https://d", "protocol": "openai-chat", "health": "down"}]}
    )
    policy_store = OrderedRuleStore(data={"rules": []})
    policy = type("P", (), {})  # minimal duck-typed policy
    policy.application_policy = lambda app: "inherit"
    policy.application_strategy = lambda app: "inherit"
    policy.global_bypass = lambda host: False
    policy.endpoint_bypass_host = lambda host: None
    policy.endpoint_bypass_request = lambda host, path: None
    evaluator = PolicyEvaluator(policy, rules=policy_store, registry=reg, providers=providers)
    evaluator.evaluate  # attribute exists
    policy.rules_store = policy_store
    store = policy_store
    store.add_rule(
        RoutingRule(
            id="r",
            name="route to down provider",
            origin="custom",
            match=RuleMatch(),
            action=RuleAction(kind="route", model="mock-strong", provider="down"),
        )
    )
    match = reg.match("api.openai.com", 443, "POST", "/v1/responses")
    decision = evaluator.evaluate(
        app=AppIdentity(name="a", executable="/opt/a"),
        host="api.openai.com",
        port=443,
        phase="request",
        match=match,
        method="POST",
        path="/v1/responses",
        original_model="gpt-4o",
    )
    # Safe degrade: observe instead of rewriting to a dead provider.
    assert decision.decision == "keep"
    assert decision.actual_model == "gpt-4o"
    assert decision.request_modified is False
    assert decision.detail == "provider_unavailable_no_fallback_degraded_to_keep"


def test_evaluator_uses_fallback_and_records_it():
    from router.endpoints import DEFAULT_DATA, EndpointRegistry
    from router.policy import AppIdentity, OrderedRuleStore, PolicyEvaluator, RoutingRule, RuleMatch
    from router.providers import ProviderRegistry as R

    reg = EndpointRegistry(data=DEFAULT_DATA)
    providers = R(
        data={
            "providers": [
                {"id": "down", "name": "D", "baseUrl": "https://d", "protocol": "openai-chat", "health": "down"},
                {"id": "backup", "name": "B", "baseUrl": "https://b", "protocol": "openai-chat", "health": "ok"},
            ]
        }
    )
    store = OrderedRuleStore(data={"rules": []})
    policy = type("P", (), {})
    policy.application_policy = lambda app: "inherit"
    policy.application_strategy = lambda app: "inherit"
    policy.global_bypass = lambda host: False
    policy.endpoint_bypass_host = lambda host: None
    policy.endpoint_bypass_request = lambda host, path: None
    evaluator = PolicyEvaluator(policy, rules=store, registry=reg, providers=providers)
    store.add_rule(
        RoutingRule(
            id="rf",
            name="route with fallback",
            origin="custom",
            match=RuleMatch(),
            action=RuleAction(kind="route", model="mock-strong", provider="down", fallback_provider="backup"),
        )
    )
    match = reg.match("api.openai.com", 443, "POST", "/v1/responses")
    decision = evaluator.evaluate(
        app=AppIdentity(name="a", executable="/opt/a"),
        host="api.openai.com",
        port=443,
        phase="request",
        match=match,
        method="POST",
        path="/v1/responses",
    )
    assert decision.decision == "route"
    assert decision.provider == "backup"
    assert decision.fallback == {"from": "down", "to": "backup", "reason": "provider_unavailable:down"}


def test_default_registry_has_mock_provider():
    reg = default_registry()
    ids = [p.id for p in reg.list()]
    assert "mock" in ids
