import json
from pathlib import Path

from router.endpoints import EndpointRegistry, DEFAULT_DATA
from router.policy import AppIdentity, BypassPolicy


def test_openai_responses_route():
    reg = EndpointRegistry(data=DEFAULT_DATA)
    match = reg.match("api.openai.com", 443, "POST", "/v1/responses", websocket=False)
    assert match is not None
    assert match.endpoint_id == "openai-responses"
    assert match.adapter == "openai_responses"
    assert match.supported_by_gateway


def test_openai_responses_websocket_get():
    reg = EndpointRegistry(data=DEFAULT_DATA)
    match = reg.match("api.openai.com", 443, "GET", "/v1/responses", websocket=True)
    assert match is not None
    assert match.websocket is True
    assert reg.match("api.openai.com", 443, "GET", "/v1/responses", websocket=False) is None


def test_same_host_unknown_path_and_method_do_not_match():
    reg = EndpointRegistry(data=DEFAULT_DATA)
    assert reg.host_match("api.openai.com", 443) is not None
    assert reg.match("api.openai.com", 443, "POST", "/v1/models") is None
    assert reg.match("api.openai.com", 443, "DELETE", "/v1/responses") is None
    assert reg.match("api.openai.com", 443, "POST", "/v1/chat/completions") is not None


def test_anthropic_and_gemini_routes():
    reg = EndpointRegistry(data=DEFAULT_DATA)
    assert reg.match("api.anthropic.com", 443, "POST", "/v1/messages").adapter == "anthropic_messages"
    gem = reg.match(
        "generativelanguage.googleapis.com",
        443,
        "POST",
        "/v1beta/models/gemini-2.0-flash:generateContent",
    )
    assert gem is not None
    assert gem.adapter == "gemini"
    assert not gem.supported_by_gateway


def test_custom_endpoint_disabled_and_enabled(tmp_path):
    data = json.loads(json.dumps(DEFAULT_DATA))
    data["endpoints"].append(
        {
            "id": "my-custom",
            "provider": "custom",
            "hosts": ["llm.internal.example"],
            "ports": [8443],
            "protocols": ["https"],
            "adapter": "openai_chat",
            "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
        }
    )
    path = tmp_path / "endpoints.json"
    path.write_text(json.dumps(data), encoding="utf-8")
    reg = EndpointRegistry(path=path)
    assert reg.match("llm.internal.example", 8443, "POST", "/v1/chat/completions") is not None
    assert reg.match("llm.internal.example", 443, "POST", "/v1/chat/completions") is None


def test_registry_hot_reload(tmp_path):
    path = tmp_path / "endpoints.json"
    path.write_text(json.dumps(DEFAULT_DATA), encoding="utf-8")
    reg = EndpointRegistry(path=path)
    assert reg.match("new.example", 443, "POST", "/v1/chat/completions") is None
    data = json.loads(json.dumps(DEFAULT_DATA))
    data["endpoints"].append(
        {
            "id": "new",
            "provider": "custom",
            "hosts": ["new.example"],
            "ports": [443],
            "adapter": "openai_chat",
            "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
        }
    )
    path.write_text(json.dumps(data), encoding="utf-8")
    # match() must hot-reload without an explicit reload call.
    assert reg.match("new.example", 443, "POST", "/v1/chat/completions") is not None


def app(**kwargs):
    base = dict(name="agent", executable="/opt/agent", source="socket_attribution", confidence="best_effort")
    base.update(kwargs)
    return AppIdentity(**base)


def test_unknown_app_to_known_endpoint_is_gateway():
    reg = EndpointRegistry(data=DEFAULT_DATA)
    policy = BypassPolicy(data={})
    match = reg.match("api.openai.com", 443, "POST", "/v1/responses")
    decision = policy.request(app(), match, "api.openai.com", "/v1/responses", "POST")
    assert decision.to_gateway
    assert decision.reason == "known_endpoint"


def test_known_agent_to_github_is_passthrough():
    policy = BypassPolicy(data={})
    decision = policy.request(
        app(name="Codex", executable="/opt/codex"),
        None,
        "github.com",
        "/openai/codex",
        "GET",
    )
    assert decision.action == "passthrough"
    assert decision.reason == "unknown_endpoint"


def test_application_bypass_llm():
    policy = BypassPolicy(
        data={
            "applications": [
                {"signing_identifier": "com.example.private", "policy": "bypass_llm"}
            ]
        }
    )
    reg = EndpointRegistry(data=DEFAULT_DATA)
    private = app(signing_identifier="com.example.private")
    match = reg.match("api.openai.com", 443, "POST", "/v1/responses")
    assert policy.pre_tls(private, "api.openai.com", 443, reg.host_match("api.openai.com", 443)).action == "passthrough"
    assert policy.request(private, match, "api.openai.com", "/v1/responses", "POST").action == "passthrough"


def test_application_bypass_all():
    policy = BypassPolicy(
        data={"applications": [{"executable": "/opt/private-agent", "policy": "bypass_all"}]}
    )
    private = app(executable="/opt/private-agent")
    assert policy.pre_tls(private, "api.openai.com", 443, object()).action == "passthrough"


def test_endpoint_bypass_host_and_path():
    policy = BypassPolicy(
        data={
            "bypass_endpoints": [
                {"host": "private.example.com"},
                {"host": "api.openai.com", "paths": ["/v1/models"]},
            ]
        }
    )
    reg = EndpointRegistry(data=DEFAULT_DATA)
    match = reg.match("api.openai.com", 443, "POST", "/v1/responses")
    assert policy.pre_tls(app(), "private.example.com", 443, object()).action == "passthrough"
    # A path-only bypass does not tunnel before TLS; it is decided after TLS.
    assert policy.pre_tls(app(), "api.openai.com", 443, reg.host_match("api.openai.com", 443)).action == "gateway"
    assert policy.request(app(), match, "api.openai.com", "/v1/models", "GET").action == "passthrough"
    assert policy.request(app(), match, "api.openai.com", "/v1/responses", "POST").to_gateway


def test_global_bypass_has_highest_precedence():
    policy = BypassPolicy(data={"global_bypass_hosts": ["github.com"]})
    assert policy.pre_tls(app(), "github.com", 443, object()).action == "passthrough"
    assert policy.request(app(), None, "github.com", "/x", "GET").action == "passthrough"


def test_policy_override_persists(tmp_path):
    overrides = tmp_path / "policy-overrides.json"
    policy = BypassPolicy(data={}, overrides_path=overrides)
    identity = app(signing_identifier="com.example.agent")
    assert policy.application_policy(identity) == "inherit"
    policy.set_application_policy(identity.stable_key, "bypass_llm")
    assert policy.application_policy(identity) == "bypass_llm"
    reloaded = BypassPolicy(data={}, overrides_path=overrides)
    assert reloaded.application_policy(identity) == "bypass_llm"
