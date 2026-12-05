"""Stage 4: adapter support-surface declarations (task book §B).

Each adapter must declare methods/paths/streaming/WebSocket/subprotocol/
request-response-usage schema/cancellation.  Gemini is recognized but must
NOT pretend to be supported; unknown/unimplemented adapters fall back to
safe passthrough.
"""

from router.endpoints import (
    ADAPTER_CAPABILITIES,
    ADAPTER_PROTOCOLS,
    DEFAULT_DATA,
    GATEWAY_ADAPTERS,
    EndpointRegistry,
)


def test_every_supported_adapter_declares_full_surface():
    required = (
        "adapter",
        "protocol",
        "contractProtocol",
        "methods",
        "paths",
        "streaming",
        "websocket",
        "subprotocols",
        "requestSchema",
        "responseSchema",
        "usageSchema",
        "cancellation",
        "gatewaySupport",
    )
    for name, capability in ADAPTER_CAPABILITIES.items():
        data = capability.to_dict()
        for key in required:
            assert key in data, f"{name} missing {key}"
        assert data["methods"], f"{name} must declare methods"
        assert data["paths"], f"{name} must declare paths"
        assert data["requestSchema"] and data["responseSchema"] and data["usageSchema"]
        assert data["cancellation"], f"{name} must declare cancellation behaviour"


def test_gateway_adapters_derive_from_capabilities():
    expected = {name for name, cap in ADAPTER_CAPABILITIES.items() if cap.gateway_support}
    assert GATEWAY_ADAPTERS == expected


def test_openai_chat_capability():
    cap = ADAPTER_CAPABILITIES["openai_chat"]
    assert cap.methods == ("POST",)
    assert "/v1/chat/completions" in cap.paths
    assert cap.streaming and not cap.websocket
    assert cap.gateway_support
    assert "prompt_tokens" in cap.usage_schema and "completion_tokens" in cap.usage_schema
    assert "disconnect" in cap.cancellation


def test_openai_responses_websocket_capability():
    cap = ADAPTER_CAPABILITIES["openai_responses"]
    assert "POST" in cap.methods and "GET" in cap.methods
    assert "/v1/responses" in cap.paths and "/backend-api/codex/responses" in cap.paths
    assert cap.websocket
    # JSON text frames only: no client subprotocol is claimed as understood.
    assert cap.subprotocols == ()
    assert "interrupt" in cap.cancellation


def test_anthropic_sse_capability():
    cap = ADAPTER_CAPABILITIES["anthropic_messages"]
    assert cap.methods == ("POST",) and cap.paths == ("/v1/messages",)
    assert cap.streaming and not cap.websocket
    assert "input_tokens" in cap.usage_schema and "cache_read_input_tokens" in cap.usage_schema


def test_gemini_recognized_but_not_supported():
    cap = ADAPTER_CAPABILITIES["gemini"]
    assert not cap.gateway_support
    assert "not" in cap.note.lower() or "passthrough" in cap.note.lower()
    reg = EndpointRegistry(data=DEFAULT_DATA)
    match = reg.match(
        "generativelanguage.googleapis.com",
        443,
        "POST",
        "/v1beta/models/gemini-2.0-flash:generateContent",
    )
    assert match is not None
    assert match.adapter == "gemini"
    assert not match.supported_by_gateway
    assert match.capability is not None and not match.capability.gateway_support


def test_openai_compat_custom_endpoint_routes_via_chat_codec():
    # contract §1.9 protocol enum value openai-compat is represented by the
    # openai_compat adapter and reuses the openai_chat wire protocol.
    assert ADAPTER_PROTOCOLS["openai_compat"] == ADAPTER_PROTOCOLS["openai_chat"]
    assert ADAPTER_CAPABILITIES["openai_compat"].contract_protocol == "openai-compat"
    data = {
        "version": 1,
        "endpoints": [
            {
                "id": "my-compat",
                "provider": "self-hosted",
                "hosts": ["llm.corp.internal"],
                "ports": [443],
                "protocols": ["https"],
                "adapter": "openai_compat",
                "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
            }
        ],
    }
    reg = EndpointRegistry(data=data)
    match = reg.match("llm.corp.internal", 443, "POST", "/v1/chat/completions")
    assert match is not None
    assert match.supported_by_gateway
    assert match.capability.contract_protocol == "openai-compat"


def test_unknown_adapter_write_rejected():
    reg = EndpointRegistry(data=DEFAULT_DATA)
    data = {
        "version": 1,
        "endpoints": [
            {
                "id": "weird",
                "provider": "x",
                "hosts": ["weird.example"],
                "ports": [443],
                "adapter": "not_a_real_adapter",
                "routes": [{"path": "/", "methods": ["POST"]}],
            }
        ],
    }
    try:
        reg.write(data)
    except ValueError:
        return
    raise AssertionError("unknown adapter must be rejected")


def test_registry_snapshot_exposes_capabilities():
    reg = EndpointRegistry(data=DEFAULT_DATA)
    snapshot = reg.snapshot()
    assert "adapters" in snapshot and "gemini" in snapshot["adapters"]
    by_id = {item["id"]: item for item in snapshot["endpoints"]}
    gem = by_id["gemini-generate"]
    assert gem["capability"]["gatewaySupport"] is False
    resp = by_id["openai-responses"]
    assert resp["capability"]["websocket"] is True
