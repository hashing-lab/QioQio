"""Stage 4: control API surface for the canonical rule set (contract §3.7).

Covers: GET/POST/PATCH/DELETE /api/rules, /api/rules/reorder,
/api/rules/dry-run (same evaluator as the data plane), canonical
``{strategy}`` PATCH on /api/applications (upsert/delete of the origin=agent
rule), and the /api/policy evaluator-input snapshot.
"""

import json
import socket
import threading
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer

import pytest

from router.control import ApiState, make_handler
from router.discovery import DiscoveryStore
from router.endpoints import DEFAULT_DATA, EndpointRegistry
from router.policy import (
    AppIdentity,
    BypassPolicy,
    OrderedRuleStore,
    RoutingRule,
    RuleAction,
    RuleMatch,
)
from router.providers import InMemoryKeyStore, ProviderRegistry


class StubSupervisor:
    def __init__(self, discovery, registry, policy):
        self.discovery = discovery
        self.registry = registry
        self.policy = policy

    def status(self):
        return {"health": {"frontend": True}}


def free_port():
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


@pytest.fixture()
def api(tmp_path, monkeypatch):
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    monkeypatch.setattr("router.config.qioqio_config_file", lambda: tmp_path / "appsupport" / "config.json")
    monkeypatch.setenv("AGENT_ROUTER_PROVIDERS", str(tmp_path / "providers.json"))
    discovery = DiscoveryStore(tmp_path / "discovery.jsonl")
    registry = EndpointRegistry(data=DEFAULT_DATA)
    policy = BypassPolicy(
        data={},
        overrides_path=tmp_path / "overrides.json",
        rules=OrderedRuleStore(path=tmp_path / "rules.json", data={"rules": []}),
    )
    state = ApiState(
        StubSupervisor(discovery, registry, policy),
        token="test-capability-token",
        rate_limit_per_minute=10000,
    )
    state.providers = ProviderRegistry(
        data={
            "providers": [
                {"id": "mock", "name": "Mock", "baseUrl": "http://127.0.0.1:8787", "protocol": "openai-compat", "health": "ok"}
            ]
        },
        keystore=InMemoryKeyStore(),
    )
    # ApiState wires its own registry into the canonical evaluator (§4.2);
    # a test replacement must re-attach so dry-run stays provider-aware.
    state.policy.attach_providers(state.providers)
    server = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(state))
    server.daemon_threads = True
    state.server_port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    port = server.server_address[1]
    yield port, discovery, policy, state
    server.shutdown()
    thread.join(timeout=3)
    server.server_close()


def request(port, path, method="GET", payload=None, token="test-capability-token"):
    data = json.dumps(payload).encode() if payload is not None else None
    headers = {}
    if data:
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}",
        data=data,
        method=method,
        headers=headers,
    )
    try:
        with urllib.request.urlopen(req, timeout=5) as response:
            return response.status, json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read() or b"{}")


def test_get_rules_appends_default_last(api):
    port, _, _, _ = api
    status, body = request(port, "/api/rules")
    assert status == 200
    rules = body["rules"]
    assert rules[-1]["id"] == "default"
    assert rules[-1]["origin"] == "default"
    assert rules[-1]["action"]["kind"] == "keep"


def test_create_patch_delete_rule_lifecycle(api):
    port, _, _, _ = api
    rule = {
        "id": "route-claude",
        "name": "Route Claude",
        "origin": "custom",
        "match": {"endpoint": "anthropic-messages"},
        "action": {"kind": "route", "model": "mock-strong", "provider": "mock"},
    }
    status, body = request(port, "/api/rules", "POST", rule)
    assert status == 201 and body["rule"]["id"] == "route-claude"
    status, body = request(port, "/api/rules")
    ids = [item["id"] for item in body["rules"]]
    assert ids == ["route-claude", "default"]
    status, body = request(port, "/api/rules/route-claude", "PATCH", {"enabled": False, "name": "paused"})
    assert status == 200 and body["rule"]["enabled"] is False
    status, body = request(port, "/api/rules/route-claude", "DELETE")
    assert status == 200 and body["ok"] is True
    status, body = request(port, "/api/rules/route-claude", "DELETE")
    assert status == 404


def test_reorder_rules(api):
    port, _, _, _ = api
    for rid in ("a", "b"):
        request(
            port,
            "/api/rules",
            "POST",
            {"id": rid, "name": rid, "origin": "custom", "match": {}, "action": {"kind": "keep"}},
        )
    status, body = request(port, "/api/rules/reorder", "POST", {"ids": ["b", "a"]})
    assert status == 200
    ids = [item["id"] for item in body["rules"]]
    assert ids == ["b", "a"]
    status, body = request(port, "/api/rules")
    assert [item["id"] for item in body["rules"]][:2] == ["b", "a"]
    status, _ = request(port, "/api/rules/reorder", "POST", {"ids": ["b", "ghost"]})
    assert status == 400


def test_patch_agent_rule_with_inherit_deletes_it(api):
    port, _, _, _ = api
    request(
        port,
        "/api/rules",
        "POST",
        {
            "id": "agent:abc",
            "name": "agent rule",
            "origin": "agent",
            "match": {"app": "signing:com.example"},
            "action": {"kind": "route", "model": "mock-fast"},
        },
    )
    status, body = request(port, "/api/rules/agent:abc", "PATCH", {"action": {"kind": "inherit"}})
    assert status == 200 and body["rule"] is None  # deleted, not patched
    status, body = request(port, "/api/rules")
    assert all(item["id"] != "agent:abc" for item in body["rules"])


def test_patch_custom_rule_inherit_rejected(api):
    port, _, _, _ = api
    request(
        port,
        "/api/rules",
        "POST",
        {"id": "custom-x", "name": "x", "origin": "custom", "match": {}, "action": {"kind": "keep"}},
    )
    status, _ = request(port, "/api/rules/custom-x", "PATCH", {"action": {"kind": "inherit"}})
    assert status == 400


def test_dry_run_same_evaluator_as_data_plane(api):
    port, _, policy, _ = api
    policy.rules_store.add_rule(
        RoutingRule(
            id="dry",
            name="dry",
            origin="custom",
            match=RuleMatch(endpoint="openai-responses"),
            action=RuleAction(kind="keep"),
        )
    )
    payload = {
        "appStableKey": "signing:com.example.agent",
        "host": "api.openai.com",
        "port": 443,
        "path": "/v1/responses",
        "method": "POST",
        "ingressMode": "system_proxy",
    }
    status, body = request(port, "/api/rules/dry-run", "POST", payload)
    assert status == 200
    assert body["decision"] == "keep"
    assert body["phase"] == "request"
    assert body["strategy"] == {"kind": "keep"}
    assert body["endpointId"] == "openai-responses"
    assert any(step["ruleId"] == "dry" and step["matched"] for step in body["trace"])
    # both phases share the same evaluator and agree on the data-plane family
    assert body["phases"]["pre_tls"]["decision"] == body["phases"]["request"]["decision"]
    # unknown host: passthrough in both phases
    status, body = request(port, "/api/rules/dry-run", "POST", {"host": "github.com", "port": 443})
    assert status == 200 and body["decision"] == "passthrough"
    status, _ = request(port, "/api/rules/dry-run", "POST", {"port": 443})
    assert status == 400


def test_applications_patch_canonical_strategy_upserts_agent_rule(api):
    port, discovery, policy, _ = api
    identity = AppIdentity(
        name="Agent",
        executable="/opt/agent",
        signing_identifier="com.example.agent",
        source="socket_attribution",
        confidence="best_effort",
    )
    discovery.observe(identity, host="api.openai.com")
    status, body = request(port, "/api/discovery")
    app_id = body["applications"][0]["applicationId"]
    status, body = request(
        port,
        f"/api/applications/{app_id}",
        "PATCH",
        {"strategy": {"kind": "route", "model": "mock-strong", "provider": "mock"}},
    )
    assert status == 200
    assert body["rule"]["origin"] == "agent"
    assert policy.application_strategy(identity) == "route"
    status, body = request(port, "/api/rules")
    agent_rules = [item for item in body["rules"] if item["origin"] == "agent"]
    assert len(agent_rules) == 1
    # inherit deletes the agent rule again
    status, body = request(port, f"/api/applications/{app_id}", "PATCH", {"strategy": {"kind": "inherit"}})
    assert status == 200 and body["rule"] is None
    assert policy.application_strategy(identity) == "inherit"
    # legacy vocabulary still accepted
    status, body = request(port, f"/api/applications/{app_id}", "PATCH", {"policy": "bypass_llm"})
    assert status == 200
    assert policy.application_policy(identity) == "bypass_llm"


def test_policy_snapshot_endpoint(api):
    port, _, _, _ = api
    status, body = request(port, "/api/policy")
    assert status == 200
    assert body["defaultAction"] == {"kind": "keep"}
    assert "bypass" in body
    assert "gemini" in body["adapters"]


def test_providers_endpoint_metadata_only(api):
    port, _, _, state = api
    status, body = request(port, "/api/providers")
    assert status == 200
    assert body["providers"][0]["id"] == "mock"
    assert body["providers"][0]["keyStored"] is False
    # key round trip through the API: material goes in, never comes back
    status, _ = request(port, "/api/providers/mock/key", "PUT", {"key": "sk-never-echo-42"})
    assert status == 204
    status, body = request(port, "/api/providers")
    assert body["providers"][0]["keyStored"] is True
    assert "sk-never-echo-42" not in json.dumps(body)
    status, _ = request(port, "/api/providers/ghost/key", "PUT", {"key": "x"})
    assert status == 404
    status, _ = request(port, "/api/providers/mock/key", "DELETE")
    assert status == 204
    status, body = request(port, "/api/providers")
    assert body["providers"][0]["keyStored"] is False


def test_provider_patch_and_delete_api(api):
    port, _, _, _ = api
    status, body = request(port, "/api/providers", "POST", {
        "id": "selfhost",
        "name": "Self hosted",
        "baseUrl": "http://127.0.0.1:9000",
        "protocol": "openai-compat",
        "hosts": ["127.0.0.1"],
    })
    assert status == 201 and body["id"] == "selfhost"
    status, body = request(port, "/api/providers/selfhost", "PATCH", {"health": "degraded"})
    assert status == 200 and body["health"] == "degraded"
    status, body = request(port, "/api/providers/selfhost", "PATCH", {"protocol": "not-a-proto"})
    assert status in (400, 500)
    status, body = request(port, "/api/providers/selfhost", "DELETE")
    assert status == 200 and body["ok"] is True
    status, _ = request(port, "/api/providers/selfhost", "DELETE")
    assert status == 404
    status, body = request(port, "/api/providers/selfhost/test", "POST", {})
    assert status == 404


def test_dry_run_provider_fallback_matches_data_plane(api):
    """POLICY-1 (contract §4.2): the control-plane evaluator resolves
    providers exactly like the data plane.  With the target provider disabled
    the route decision degrades to keep with the provider-unavailable detail —
    never a dry-run answer that disagrees with real routing."""
    from router.policy import PolicyEvaluator

    port, _, _, state = api
    state.providers = ProviderRegistry(
        data={
            "providers": [
                {
                    "id": "anthropic",
                    "name": "Anthropic",
                    "baseUrl": "https://api.anthropic.com",
                    "protocol": "anthropic",
                    "health": "ok",
                    "enabled": False,
                }
            ]
        },
        keystore=InMemoryKeyStore(),
    )
    state.policy.attach_providers(state.providers)
    state.policy.rules_store.add_rule(
        RoutingRule.from_dict(
            {
                "id": "route-anthropic",
                "name": "route anthropic",
                "enabled": True,
                "origin": "custom",
                "match": {"endpoint": "anthropic-messages"},
                "action": {"kind": "route", "model": "claude-x", "provider": "anthropic"},
            }
        )
    )
    payload = {
        "host": "api.anthropic.com",
        "port": 443,
        "path": "/v1/messages",
        "method": "POST",
        "ingressMode": "system_proxy",
    }
    status, body = request(port, "/api/rules/dry-run", "POST", payload)
    assert status == 200
    # Same degradation the data plane produces (llm_interceptor passes the
    # same registry): provider disabled + no usable fallback → decision keep,
    # while ``strategy`` honestly records what the user asked (route).
    assert body["decision"] == "keep"
    assert body["strategy"] == {"kind": "route"}
    assert not body.get("provider")
    assert "provider_unavailable" in str(body.get("detail") or "")
    # And the in-process evaluator used by the data plane agrees byte-for-byte.
    direct = state.policy._evaluator.dry_run(
        state.registry, host="api.anthropic.com", port=443, path="/v1/messages"
    )
    assert direct["phases"]["request"]["decision"] == "keep"
    # The OLD wiring (no providers) would have kept the route decision —
    # pin the divergence so it cannot silently come back.
    bare = PolicyEvaluator(state.policy, rules=state.policy.rules_store).dry_run(
        state.registry, host="api.anthropic.com", port=443, path="/v1/messages"
    )
    assert bare["phases"]["request"]["decision"] == "route"


def test_endpoint_patch_and_delete_api(api, tmp_path):
    """Contract §3.5: custom endpoint entries support PATCH/DELETE; built-ins
    refuse DELETE with 409."""
    port, _, _, state = api
    # A file-backed registry in the test's tmp dir (never the repo config/).
    state.registry = EndpointRegistry(path=tmp_path / "endpoints.json")
    status, body = request(port, "/api/endpoints", "PUT", {"endpoints": [
        {"id": "anthropic-messages", "provider": "anthropic", "hosts": ["api.anthropic.com"],
         "ports": [443], "protocols": ["https"], "adapter": "anthropic_messages",
         "routes": [{"path": "/v1/messages", "methods": ["POST"]}]},
        {"id": "selfhost", "provider": "custom", "hosts": ["llm.selfhost.local"],
         "ports": [443], "protocols": ["https"], "adapter": "openai_chat",
         "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}]},
    ]})
    assert status == 200
    status, body = request(port, "/api/endpoints/selfhost", "PATCH", {"hosts": ["llm2.selfhost.local"]})
    assert status == 200 and body["hosts"] == ["llm2.selfhost.local"]
    status, body = request(port, "/api/endpoints/selfhost", "PATCH", {"adapter": "not-an-adapter"})
    assert status == 400
    status, body = request(port, "/api/endpoints/selfhost", "DELETE")
    assert status == 200 and body["deleted"] == "selfhost"
    status, _ = request(port, "/api/endpoints/selfhost", "DELETE")
    assert status == 404
    status, body = request(port, "/api/endpoints/anthropic-messages", "DELETE")
    assert status == 409 and body["error"] == "builtin_endpoint"
