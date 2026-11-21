"""Configurable LLM endpoint registry.

The registry is the primary routing input.  An application does not have to be
known in advance: if it reaches the local proxy and the request matches an
enabled endpoint route, the request is eligible for the local gateway.

Matching happens in two stages:

* pre-TLS (CONNECT): host + port only; this decides whether to MITM or tunnel.
* post-TLS (HTTP request): host + port + method + path (+ WebSocket upgrade);
  this decides whether the request can be rewritten to the gateway.
"""

from __future__ import annotations

import fnmatch
import json
import re
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterable

from capture.llm import ANTHROPIC_MESSAGES, OPENAI_CHAT, OPENAI_RESPONSES
from router.config import endpoints_file

ADAPTER_PROTOCOLS = {
    "openai_responses": OPENAI_RESPONSES,
    "openai_chat": OPENAI_CHAT,
    "openai_compat": OPENAI_CHAT,
    "anthropic_messages": ANTHROPIC_MESSAGES,
    "gemini": "gemini",
}


@dataclass(frozen=True)
class AdapterCapability:
    """Declared support surface of one protocol adapter (stage-4 task §B).

    Each adapter states exactly what it handles.  Anything outside the
    declaration is a safe passthrough, never a forced rewrite.  ``gemini`` is
    recognized so traffic is attributed and logged, but it must not pretend to
    be supported (``gateway_support=False``).
    """

    adapter: str
    protocol: str  # wire protocol constant (capture.llm)
    contract_protocol: str  # contract §1.9 Provider.protocol enum value
    methods: tuple[str, ...]
    paths: tuple[str, ...]
    streaming: bool
    websocket: bool
    subprotocols: tuple[str, ...]  # offered client subprotocols we understand
    request_schema: str
    response_schema: str
    usage_schema: str
    cancellation: str
    gateway_support: bool
    note: str = ""

    def to_dict(self) -> dict[str, Any]:
        return {
            "adapter": self.adapter,
            "protocol": self.protocol,
            "contractProtocol": self.contract_protocol,
            "methods": list(self.methods),
            "paths": list(self.paths),
            "streaming": self.streaming,
            "websocket": self.websocket,
            "subprotocols": list(self.subprotocols),
            "requestSchema": self.request_schema,
            "responseSchema": self.response_schema,
            "usageSchema": self.usage_schema,
            "cancellation": self.cancellation,
            "gatewaySupport": self.gateway_support,
            "note": self.note,
        }


ADAPTER_CAPABILITIES: dict[str, AdapterCapability] = {
    "openai_chat": AdapterCapability(
        adapter="openai_chat",
        protocol=OPENAI_CHAT,
        contract_protocol="openai-chat",
        methods=("POST",),
        paths=("/v1/chat/completions",),
        streaming=True,  # SSE chunks with [DONE] sentinel
        websocket=False,
        subprotocols=(),
        request_schema="openai.chat.completions.v1 (model/messages/tools/stream)",
        response_schema="openai.chat.completion.v1 (choices/message/tool_calls)",
        usage_schema="openai.usage.v1: prompt_tokens/completion_tokens/total_tokens (+prompt_tokens_details.cached_tokens)",
        cancellation="client disconnect stops the SSE stream; upstream write errors mark client_disconnected",
        gateway_support=True,
    ),
    "openai_compat": AdapterCapability(
        adapter="openai_compat",
        protocol=OPENAI_CHAT,
        contract_protocol="openai-compat",
        methods=("POST",),
        paths=("/v1/chat/completions",),
        streaming=True,
        websocket=False,
        subprotocols=(),
        request_schema="openai.chat.completions.v1 (OpenAI-compatible custom endpoints)",
        response_schema="openai.chat.completion.v1",
        usage_schema="openai.usage.v1",
        cancellation="client disconnect stops the SSE stream",
        gateway_support=True,
        note="OpenAI-compatible custom endpoints ride the openai_chat codec; unknown fields must be preserved or the request falls back to safe passthrough",
    ),
    "openai_responses": AdapterCapability(
        adapter="openai_responses",
        protocol=OPENAI_RESPONSES,
        contract_protocol="openai-responses",
        methods=("POST", "GET"),  # GET is the native WebSocket upgrade
        paths=("/v1/responses", "/backend-api/codex/responses"),
        streaming=True,  # SSE events for HTTP; text frames for WS
        websocket=True,
        subprotocols=(),  # JSON text frames only; no subprotocol negotiation
        request_schema="openai.responses.v1 (model/input/tools/instructions; response.create over WS)",
        response_schema="openai.response.v1 event stream (response.created/…/response.completed)",
        usage_schema="openai.responses.usage.v1: input_tokens/output_tokens/total_tokens (+input_tokens_details.cached_tokens)",
        cancellation="response.interrupt (WS) or client disconnect (SSE)",
        gateway_support=True,
        note="Codex native WSS path is transparent; WebSocket is never downgraded to HTTP",
    ),
    "anthropic_messages": AdapterCapability(
        adapter="anthropic_messages",
        protocol=ANTHROPIC_MESSAGES,
        contract_protocol="anthropic",
        methods=("POST",),
        paths=("/v1/messages",),
        streaming=True,  # SSE: message_start/content_block_delta/message_stop
        websocket=False,
        subprotocols=(),
        request_schema="anthropic.messages.v1 (model/messages/system/tools/stream)",
        response_schema="anthropic.message.v1 (content blocks, tool_use)",
        usage_schema="anthropic.usage.v1: input_tokens/output_tokens (+cache_creation_input_tokens/cache_read_input_tokens)",
        cancellation="client disconnect stops the SSE stream",
        gateway_support=True,
    ),
    "gemini": AdapterCapability(
        adapter="gemini",
        protocol="gemini",
        contract_protocol="gemini",
        methods=("POST",),
        paths=(
            "/v1beta/models/*:generateContent",
            "/v1beta/models/*:streamGenerateContent",
            "/v1/models/*:generateContent",
        ),
        streaming=True,  # recognized upstream, but not answered by the gateway
        websocket=False,
        subprotocols=(),
        request_schema="gemini.generateContent.v1 (recognized for identification only)",
        response_schema="gemini.generateContent.v1 (not emulated)",
        usage_schema="gemini.usageMetadata.v1 (not emulated)",
        cancellation="client disconnect (raw tunnel)",
        gateway_support=False,
        note="Gemini traffic is identified and logged but never rewritten: no compatible adapter is implemented, so it is a safe passthrough",
    ),
}

# Adapters the local gateway can actually answer (derived from capabilities).
GATEWAY_ADAPTERS = frozenset(
    name for name, capability in ADAPTER_CAPABILITIES.items() if capability.gateway_support
)

DEFAULT_DATA: dict[str, Any] = {
    "version": 1,
    "endpoints": [
        {
            "id": "openai-responses",
            "provider": "openai",
            "hosts": ["api.openai.com"],
            "ports": [443],
            "protocols": ["https", "websocket"],
            "adapter": "openai_responses",
            "routes": [
                {
                    "path": "/v1/responses",
                    "methods": ["POST"],
                    "protocols": ["https"],
                },
                {
                    "path": "/v1/responses",
                    "methods": ["GET"],
                    "protocols": ["websocket"],
                }
            ],
        },
        {
            "id": "openai-chat",
            "provider": "openai",
            "hosts": ["api.openai.com"],
            "ports": [443],
            "protocols": ["https"],
            "adapter": "openai_chat",
            "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
        },
        {
            "id": "anthropic-messages",
            "provider": "anthropic",
            "hosts": ["api.anthropic.com"],
            "ports": [443],
            "protocols": ["https"],
            "adapter": "anthropic_messages",
            "routes": [{"path": "/v1/messages", "methods": ["POST"]}],
        },
        {
            "id": "openai-codex-backend",
            "provider": "openai",
            "hosts": ["chatgpt.com"],
            "ports": [443],
            "protocols": ["https", "websocket"],
            "adapter": "openai_responses",
            "routes": [
                {
                    "path": "/backend-api/codex/responses",
                    "methods": ["POST", "GET"],
                    "protocols": ["https", "websocket"],
                }
            ],
        },
        {
            "id": "gemini-generate",
            "provider": "google",
            "hosts": ["generativelanguage.googleapis.com"],
            "ports": [443],
            "protocols": ["https"],
            "adapter": "gemini",
            "routes": [
                {
                    "path": "/v1beta/models/*:generateContent",
                    "methods": ["POST"],
                },
                {
                    "path": "/v1beta/models/*:streamGenerateContent",
                    "methods": ["POST"],
                },
                {
                    "path": "/v1/models/*:generateContent",
                    "methods": ["POST"],
                },
            ],
        },
        {
            "id": "custom-openai-compatible-example",
            "provider": "custom",
            "hosts": ["api.custom-llm.local"],
            "ports": [443],
            "protocols": ["https"],
            "adapter": "openai_chat",
            "enabled": False,
            "routes": [{"path": "/v1/chat/completions", "methods": ["POST"]}],
        },
    ],
}


@dataclass(frozen=True)
class RouteRule:
    path: str
    methods: tuple[str, ...]
    protocols: tuple[str, ...]
    enabled: bool = True

    def matches(self, method: str, path: str, websocket: bool) -> bool:
        if not self.enabled:
            return False
        if method.upper() not in self.methods:
            return False
        if websocket and "websocket" not in self.protocols:
            return False
        if not websocket and "https" not in self.protocols:
            return False
        return _path_matches(path, self.path)


@dataclass(frozen=True)
class EndpointRule:
    id: str
    provider: str
    hosts: tuple[str, ...]
    ports: tuple[int, ...]
    protocols: tuple[str, ...]
    adapter: str
    routes: tuple[RouteRule, ...]
    enabled: bool = True

    @property
    def capability(self) -> AdapterCapability | None:
        return ADAPTER_CAPABILITIES.get(self.adapter)

    def host_matches(self, host: str, port: int) -> bool:
        if not self.enabled:
            return False
        if self.ports and port not in self.ports:
            return False
        return any(fnmatch.fnmatchcase(host.lower().rstrip("."), pattern.lower()) for pattern in self.hosts)

    def route_matches(self, method: str, path: str, websocket: bool) -> RouteRule | None:
        for route in self.routes:
            if route.matches(method, path, websocket):
                return route
        return None


@dataclass(frozen=True)
class EndpointMatch:
    endpoint_id: str
    provider: str
    adapter: str
    protocol: str
    host: str
    port: int
    route_path: str
    websocket: bool

    @property
    def capability(self) -> AdapterCapability | None:
        return ADAPTER_CAPABILITIES.get(self.adapter)

    @property
    def supported_by_gateway(self) -> bool:
        return self.adapter in GATEWAY_ADAPTERS


def _path_matches(path: str, pattern: str) -> bool:
    value = path.split("?", 1)[0] or "/"
    if pattern.startswith("re:"):
        try:
            return re.fullmatch(pattern[3:], value) is not None
        except re.error:
            return False
    if any(ch in pattern for ch in "*?["):
        return fnmatch.fnmatchcase(value, pattern)
    return value.rstrip("/") == pattern.rstrip("/")


def _parse_route(raw: dict[str, Any]) -> RouteRule:
    path = str(raw.get("path") or "/")
    methods = tuple(str(item).upper() for item in raw.get("methods") or ["POST"])
    protocols = tuple(str(item).lower() for item in raw.get("protocols") or ["https"])
    return RouteRule(path=path, methods=methods, protocols=protocols, enabled=bool(raw.get("enabled", True)))


def _parse_endpoint(raw: dict[str, Any]) -> EndpointRule:
    adapter = str(raw.get("adapter") or "openai_responses")
    routes = tuple(_parse_route(item) for item in raw.get("routes") or [] if isinstance(item, dict))
    ports = tuple(int(item) for item in raw.get("ports") or [443])
    protocols = tuple(str(item).lower() for item in raw.get("protocols") or ["https"])
    hosts = tuple(str(item).lower().rstrip(".") for item in raw.get("hosts") or [] if item)
    return EndpointRule(
        id=str(raw.get("id") or "endpoint"),
        provider=str(raw.get("provider") or "custom"),
        hosts=hosts,
        ports=ports,
        protocols=protocols,
        adapter=adapter,
        routes=routes,
        enabled=bool(raw.get("enabled", True)),
    )


class EndpointRegistry:
    """Hot-reloadable endpoint registry."""

    def __init__(self, path: str | Path | None = None, data: dict[str, Any] | None = None):
        self.path = Path(path) if path else endpoints_file()
        self._lock = threading.RLock()
        self._mtime_ns: int | None = None
        self._endpoints: tuple[EndpointRule, ...] = ()
        self._load_error = ""
        self._static = data is not None
        if data is not None:
            self._apply(data)
        else:
            self.reload(force=True)

    # -- loading ---------------------------------------------------------

    def _apply(self, data: dict[str, Any]) -> None:
        raw_endpoints = data.get("endpoints") if isinstance(data, dict) else None
        if not isinstance(raw_endpoints, list):
            raw_endpoints = DEFAULT_DATA["endpoints"]
        parsed = tuple(_parse_endpoint(item) for item in raw_endpoints if isinstance(item, dict))
        with self._lock:
            self._endpoints = parsed

    def reload(self, force: bool = False) -> bool:
        try:
            stat = self.path.stat()
            mtime = stat.st_mtime_ns
        except OSError:
            if force or not self._endpoints:
                self._apply(DEFAULT_DATA)
                self._mtime_ns = None
            return False
        if not force and self._mtime_ns == mtime:
            return False
        try:
            data = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            self._load_error = str(exc)
            if not self._endpoints:
                self._apply(DEFAULT_DATA)
            return False
        self._apply(data)
        self._mtime_ns = mtime
        self._load_error = ""
        return True

    def reload_if_changed(self) -> bool:
        if self._static:
            return False
        return self.reload(force=False)

    # -- queries ---------------------------------------------------------

    @property
    def endpoints(self) -> tuple[EndpointRule, ...]:
        with self._lock:
            return self._endpoints

    @property
    def load_error(self) -> str:
        return self._load_error

    def host_match(self, host: str, port: int) -> EndpointRule | None:
        self.reload_if_changed()
        normalized = host.lower().rstrip(".")
        for endpoint in self.endpoints:
            if endpoint.host_matches(normalized, port):
                return endpoint
        return None

    def match(
        self,
        host: str,
        port: int,
        method: str,
        path: str,
        websocket: bool = False,
    ) -> EndpointMatch | None:
        # A host can have multiple endpoint entries (for example
        # api.openai.com/v1/responses and /v1/chat/completions).  Iterate all
        # matching endpoints rather than stopping at the first host match.
        self.reload_if_changed()
        normalized = host.lower().rstrip(".")
        for endpoint in self.endpoints:
            if not endpoint.host_matches(normalized, port):
                continue
            route = endpoint.route_matches(method.upper(), path, websocket)
            if route is None:
                continue
            protocol = ADAPTER_PROTOCOLS.get(endpoint.adapter, "")
            if not protocol:
                continue
            return EndpointMatch(
                endpoint_id=endpoint.id,
                provider=endpoint.provider,
                adapter=endpoint.adapter,
                protocol=protocol,
                host=normalized,
                port=port,
                route_path=route.path,
                websocket=websocket,
            )
        return None

    def known_hosts(self) -> tuple[str, ...]:
        hosts: list[str] = []
        for endpoint in self.endpoints:
            if not endpoint.enabled:
                continue
            for host in endpoint.hosts:
                if host not in hosts:
                    hosts.append(host)
        return tuple(hosts)

    def snapshot(self) -> dict[str, Any]:
        self.reload_if_changed()
        builtin_ids = {str(item.get("id")) for item in DEFAULT_DATA["endpoints"]}
        return {
            "version": 1,
            "path": str(self.path),
            "load_error": self._load_error,
            "adapters": {name: cap.to_dict() for name, cap in ADAPTER_CAPABILITIES.items()},
            "endpoints": [
                {
                    "id": ep.id,
                    "provider": ep.provider,
                    "hosts": list(ep.hosts),
                    "ports": list(ep.ports),
                    "protocols": list(ep.protocols),
                    "adapter": ep.adapter,
                    "enabled": ep.enabled,
                    # Contract §1.7: custom=False marks the built-in registry
                    # entries; everything else arrived via the API/file.
                    "custom": ep.id not in builtin_ids,
                    "capability": ep.capability.to_dict() if ep.capability else None,
                    "routes": [
                        {
                            "path": route.path,
                            "methods": list(route.methods),
                            "protocols": list(route.protocols),
                            "enabled": route.enabled,
                        }
                        for route in ep.routes
                    ],
                }
                for ep in self.endpoints
            ],
        }

    def write(self, data: dict[str, Any]) -> None:
        """Validate and atomically replace the registry file."""
        if not isinstance(data, dict) or not isinstance(data.get("endpoints"), list):
            raise ValueError("registry must be an object with an endpoints array")
        parsed = [_parse_endpoint(item) for item in data["endpoints"] if isinstance(item, dict)]
        if not parsed:
            raise ValueError("registry must contain at least one endpoint")
        for endpoint in parsed:
            if endpoint.enabled and endpoint.adapter not in ADAPTER_PROTOCOLS:
                raise ValueError(f"unsupported adapter: {endpoint.adapter}")
        self.path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.path.with_suffix(self.path.suffix + ".tmp")
        tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        tmp.replace(self.path)
        self.reload(force=True)


def default_registry() -> EndpointRegistry:
    return EndpointRegistry(data=DEFAULT_DATA)
