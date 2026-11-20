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
    "anthropic_messages": ANTHROPIC_MESSAGES,
    "gemini": "gemini",
}

# Adapters the local mock gateway can actually answer.  Gemini is registered
# and identifiable, but currently passes through because no compatible mock
# adapter is implemented yet.
GATEWAY_ADAPTERS = frozenset({"openai_responses", "openai_chat", "anthropic_messages"})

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
        return {
            "path": str(self.path),
            "load_error": self._load_error,
            "endpoints": [
                {
                    "id": ep.id,
                    "provider": ep.provider,
                    "hosts": list(ep.hosts),
                    "ports": list(ep.ports),
                    "protocols": list(ep.protocols),
                    "adapter": ep.adapter,
                    "enabled": ep.enabled,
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
