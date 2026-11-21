"""Loopback control API, security gate and daemon lifecycle entrypoint.

Endpoints (legacy shapes preserved, ``contractVersion`` added):
  GET  /api/health                       -- anonymous (port contract §4)
  GET  /api/status
  GET  /api/discovery
  PATCH /api/applications/<id>           {"policy": "inherit|bypass_llm|bypass_all"}
  GET  /api/endpoints
  PUT  /api/endpoints                    {"endpoints": [...]}
  GET  /api/models
  PUT  /api/models
  GET  /api/launch
  POST /api/launch                       {"executable": "...", "args": [...]}
  POST /api/launch/<sessionId>/stop
  POST /api/shutdown

Stage-1 additions:
  GET  /api/config                       product config (PortsConfig)
  PATCH /api/config                     atomic write, 409 on conflict/restart
  POST /api/takeover                    {"dryRun": bool} explicit user action
  POST /api/proxy/restore               reuse supervisor.stop(restore=True)
  GET  /api/recovery                    Recovery Journal + staleness

Security (stage-1 task book §B):
  * binds loopback only (non-loopback bind refused at startup);
  * high-entropy capability token (``state/control-api-token``, 0600) required
    on every endpoint except ``GET /api/health``;
  * ``Host`` header must be loopback (DNS-rebinding protection);
  * ``Origin`` / ``Sec-Fetch-Site`` allowlists reject cross-site browser
    origins (CSRF protection); CORS never uses wildcards;
  * per-client rate limiting and a 1 MiB request-body cap;
  * responses are scrubbed so the capability token is never echoed;
  * no generic shell execution: child processes spawn from argv arrays only,
    and ``POST /api/launch`` honors the configured launch allowlist.
"""

from __future__ import annotations

import argparse
import hmac
import json
import os
import secrets
import shutil
import signal
import subprocess
import sys
import threading
import time
from collections import deque
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from queue import Empty
from typing import Any, Callable
from urllib.parse import parse_qs, unquote, urlsplit

from router.config import (
    DEFAULT_LAUNCH_ALLOWLIST,
    ROOT,
    PortsConfig,
    QioqioConfig,
    control_token_file,
    load_qioqio_config,
    log_path,
    qioqio_config_file,
    read_json,
    save_qioqio_config,
)
from router.discovery import DiscoveryStore, is_diagnostic_stable_key
from router.endpoints import EndpointRegistry
from router.launch import AgentLaunchManager, LaunchPoolExhausted, LaunchRequest
from router.model_selection import ModelSelectionStrategy
from router.orchestrator import (
    InstanceBusyError,
    InstanceLock,
    RouterOptions,
    RouterSupervisor,
    SupervisorError,
)
from router.endpoints import ADAPTER_CAPABILITIES, DEFAULT_DATA
from router.policy import (
    AppIdentity,
    BYPASS_UNAVAILABLE_NOTE,
    BypassPolicy,
    RoutingRule,
    app_from_stable_key,
    application_bypass_available,
)
from router.recovery import pid_alive
from router.stage7 import (
    DiagnosticStore,
    FrontendLogWatcher,
    GatewayLogWatcher,
    HealthWatcher,
    RequestStore,
    RuntimeEventBus,
    SettingsStore,
    conflict_ports,
    gateway_probe,
    ingress_states,
    load_model_catalog,
    ms as _ms,
    patch_model_catalog,
    resolve_agent_from_discovery,
    sse_frame,
)
from router.stage7 import _event_seq  # noqa: PLC2701 - ring id parser for SSE
from router.system_proxy import ExternalProxyChange, SystemProxyError

CONTRACT_VERSION = 1
LOOPBACK_HOSTS = ("127.0.0.1", "localhost", "::1")
MAX_BODY_BYTES = 1024 * 1024


class ApiError(Exception):
    def __init__(self, status: int, error: str, detail: str | None = None):
        super().__init__(error)
        self.status = status
        self.error = error
        self.detail = detail


class RateLimiter:
    """Minimal sliding-window limiter; no external security platform."""

    def __init__(self, max_events: int, window_seconds: float = 60.0):
        self.max_events = max(1, int(max_events))
        self.window = window_seconds
        self._events: dict[str, deque[float]] = {}
        self._lock = threading.Lock()

    def allow(self, key: str) -> bool:
        now = time.monotonic()
        with self._lock:
            bucket = self._events.setdefault(key, deque())
            while bucket and now - bucket[0] > self.window:
                bucket.popleft()
            if len(bucket) >= self.max_events:
                return False
            bucket.append(now)
            return True


def split_host(value: str) -> tuple[str, int | None]:
    value = (value or "").strip()
    if value.startswith("["):
        host, _, rest = value[1:].partition("]")
        if rest.startswith(":") and rest[1:].isdigit():
            return host.lower(), int(rest[1:])
        return host.lower(), None
    host, _, port = value.rpartition(":")
    if host and port.isdigit():
        return host.lower(), int(port)
    return value.lower(), None


def origin_allowed(origin: str, server_port: int | None) -> bool:
    """Strict allowlist: exact loopback origins, or the desktop shell origin."""
    parts = urlsplit(origin or "")
    scheme = (parts.scheme or "").lower()
    host = (parts.hostname or "").lower()
    if scheme == "tauri" and host == "localhost":
        return True
    if scheme not in ("http", "https"):
        return False
    if host == "tauri.localhost":
        return True
    if host not in LOOPBACK_HOSTS:
        return False
    port = parts.port
    if server_port is not None and port is not None and port != server_port:
        return False
    return True


def scrub_secrets(value: Any, secrets_list: list[str]) -> Any:
    """Recursive redaction so capability tokens can never be echoed."""
    if not secrets_list:
        return value
    if isinstance(value, str):
        for secret in secrets_list:
            if secret and secret in value:
                value = value.replace(secret, "[redacted]")
        return value
    if isinstance(value, dict):
        return {key: scrub_secrets(item, secrets_list) for key, item in value.items()}
    if isinstance(value, list):
        return [scrub_secrets(item, secrets_list) for item in value]
    return value


class ApiState:
    def __init__(
        self,
        supervisor: RouterSupervisor,
        *,
        token: str | None = None,
        token_file: Path | None = None,
        rate_limit_per_minute: int | None = None,
        server_port: int | None = None,
        config: QioqioConfig | None = None,
    ):
        self.supervisor = supervisor
        self.discovery = supervisor.discovery
        self.registry = supervisor.registry
        self.policy = supervisor.policy
        self.models = ModelSelectionStrategy()
        # Stage 4: provider metadata (keys live in a KeyStore, never here) and
        # the ordered rule store shared with the canonical PolicyEvaluator
        # (BypassPolicy.rules_store; the data plane freezes snapshots from it).
        from router.providers import ProviderRegistry, production_keystore

        self.providers = ProviderRegistry(keystore=production_keystore())
        self.rules = getattr(self.policy, "rules_store", None)
        # Contract §4.2 (three-way consistency): the control-plane evaluator
        # must resolve providers exactly like the data plane, or /api/rules/
        # dry-run output diverges from real routing decisions.
        attach = getattr(self.policy, "attach_providers", None)
        if callable(attach):
            attach(self.providers)
        self.launcher = AgentLaunchManager()
        self.shutdown_requested = threading.Event()
        # Stage-7 event pipeline + UI-facing stores (contract §3.9-§3.12).
        # Threads are started by serve() once the supervisor is up; the bus
        # and stores are inert until then.
        self.event_bus = RuntimeEventBus()
        self.requests = RequestStore()
        self.diagnostics = DiagnosticStore()
        self.settings_store = SettingsStore()
        self.watchers: list[threading.Thread] = []
        self._unsubscribe_launch: Callable[[], None] | None = None
        self.token_file = Path(token_file) if token_file else control_token_file()
        if token is None:
            try:
                token = self.token_file.read_text(encoding="utf-8").strip()
            except OSError:
                token = ""
        self.token = token or ""
        self.server_port = server_port
        self.config = config
        limit = rate_limit_per_minute or (config.rate_limit_per_minute if config else 240)
        self.rate_limiter = RateLimiter(limit)

    def secrets(self) -> list[str]:
        return [self.token] if self.token else []

    # -- stage-7 composed views ---------------------------------------------

    def supervisor_phase(self) -> str:
        phase = getattr(self.supervisor, "runtime_status", None)
        if callable(phase):
            try:
                return str(phase().get("phase") or "stopped")
            except Exception:  # noqa: BLE001 - status must never 500 the UI
                return "stopped"
        return "stopped"

    def system_proxy_ok(self) -> bool:
        runtime = getattr(self.supervisor, "runtime_status", None)
        if callable(runtime):
            try:
                return str(runtime().get("systemProxy", {}).get("state")) == "ok"
            except Exception:  # noqa: BLE001
                return False
        return False

    def console_launch_running(self) -> bool:
        try:
            return any(
                str(session.get("status")) == "running"
                for session in self.launcher.sessions()
            )
        except Exception:  # noqa: BLE001
            return False

    def ingress_view(self) -> list[dict[str, Any]]:
        return ingress_states(
            self.settings_store,
            phase=self.supervisor_phase(),
            system_proxy_ok=self.system_proxy_ok(),
            console_launch_running=self.console_launch_running(),
        )

    def settings_view(self) -> dict[str, Any]:
        config, _ = load_qioqio_config()
        stored = self.settings_store.load()
        ports = config.ports.to_dict()
        # The running daemon is the truth about the live ports (the CLI flags
        # may override config.json at start; port-map §3 兼容迁移期).
        options = getattr(self.supervisor, "options", None)
        if options is not None:
            for name, attr in (
                ("frontend", "listen_port"),
                ("mitm", "mitm_port"),
                ("gateway", "gateway_port"),
                ("control", "control_port"),
                ("socks", "socks_port"),
            ):
                value = getattr(options, attr, None)
                if isinstance(value, int) and value > 0:
                    ports[name] = value
        return {
            "launchAtLogin": bool(config.launch_at_login),
            **{key: stored[key] for key in (
                "closeBehavior",
                "appearance",
                "menubarIcon",
                "storeBodies",
                "logRetention",
                "redact",
                "timeout",
                "retries",
                "concurrency",
                "telemetry",
                "httpsInspection",
            )},
            "ingress": self.ingress_view(),
            "ports": ports,
        }

    def start_watchers(self) -> None:
        """Start the stage-7 event pipeline (call after supervisor.start())."""
        resolver = resolve_agent_from_discovery(lambda: self.discovery.list(self.policy))
        gateway_log = log_path("gateway.jsonl")
        log_watcher = GatewayLogWatcher(
            path=gateway_log,
            bus=self.event_bus,
            requests=self.requests,
            diagnostics=self.diagnostics,
            resolve_agent=resolver,
            discovery_path=self.discovery.path,
        )
        # pre-TLS passthrough/bypass connections live only in frontend.jsonl
        # (contract §1.10 status="tunnel"); without this watcher the UI's
        # 透传 views would stay dead branches.
        frontend_watcher = FrontendLogWatcher(
            path=log_path("frontend.jsonl"),
            requests=self.requests,
            resolve_agent=resolver,
        )
        journal = getattr(self.supervisor, "journal", None)
        journal_path = Path(getattr(journal, "path", log_path("recovery.json")))
        health_watcher = HealthWatcher(
            bus=self.event_bus,
            diagnostics=self.diagnostics,
            journal_path=journal_path,
            upstream_provider=lambda: str(getattr(self.supervisor, "upstream", "") or ""),
        )
        self.diagnostics.seed_from_journal(
            (journal.load() if journal is not None else None) or {}, str(journal_path)
        )
        self._unsubscribe_launch = self.launcher.events.subscribe(self._on_launch_event)
        for watcher in (log_watcher, frontend_watcher, health_watcher):
            watcher.start()
            self.watchers.append(watcher)

    def stop_watchers(self) -> None:
        if self._unsubscribe_launch is not None:
            self._unsubscribe_launch()
            self._unsubscribe_launch = None
        for watcher in self.watchers:
            stop = getattr(watcher, "stop", None)
            if callable(stop):
                stop()
        self.watchers.clear()

    def _on_launch_event(self, event: dict[str, Any]) -> None:
        """Adopt launcher lifecycle events (agent launched/exited/stopped).

        The monitor records ``session.launched`` / ``session.exited`` /
        ``session.stopped``; the UI contract (§1.12) knows them as
        ``launch.updated`` with the original type preserved in the payload.
        """
        raw_type = str(event.get("type") or "")
        payload = dict(event.get("payload") or {})
        payload["launchEvent"] = raw_type or "launch.updated"
        status_by_type = {
            "session.launched": "running",
            "session.exited": "exited",
            "session.stopped": "stopped",
        }
        if raw_type in status_by_type:
            payload["status"] = status_by_type[raw_type]
        payload.setdefault("sessionId", event.get("launchSessionId"))
        self.event_bus.publish_raw(
            {
                "id": "",
                "at": _ms(time.time()),
                "type": "launch.updated",
                "source": "launch",
                "launchSessionId": event.get("launchSessionId"),
                "requestId": None,
                "agentId": payload.get("agentId"),
                "evidence": None,
                "observation": "observed",
                "confidence": payload.get("confidence"),
                "scope": "session",
                "payload": payload,
            }
        )


class ControlHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "AgentRouterControl/0.3"
    state: ApiState

    def log_message(self, fmt: str, *args: Any) -> None:
        return

    # -- security gate ----------------------------------------------------

    def _gate(self, mutating: bool = False) -> None:
        state = self.state
        client = self.client_address[0]
        if client not in ("127.0.0.1", "::1", "localhost"):
            raise ApiError(403, "forbidden_origin", "non-loopback client")
        if not state.rate_limiter.allow(client):
            raise ApiError(429, "rate_limited", "too many requests; slow down")
        host_header = self.headers.get("Host")
        if not host_header:
            raise ApiError(400, "invalid_host", "missing Host header")
        host, host_port = split_host(host_header)
        if host not in LOOPBACK_HOSTS:
            # DNS rebinding: a browser resolving an attacker domain to
            # 127.0.0.1 still carries the attacker host in `Host`.
            raise ApiError(403, "invalid_host", f"host not allowed: {host}")
        expected_port = state.server_port or host_port
        if expected_port is not None and host_port is not None and host_port != expected_port:
            raise ApiError(403, "invalid_host", "host port mismatch")
        origin = self.headers.get("Origin")
        if origin is not None and not origin_allowed(origin, state.server_port or host_port):
            raise ApiError(403, "forbidden_origin", "origin not allowed")
        fetch_site = self.headers.get("Sec-Fetch-Site")
        if fetch_site is not None and fetch_site not in ("same-origin", "none"):
            # The desktop shell (tauri://localhost page → http://127.0.0.1:18082
            # API) legitimately produces cross-site-looking fetches; a *valid*
            # capability token restores trust because only the shell holds it.
            # Unauthenticated cross-site requests (browser CSRF probes) are
            # still rejected exactly as before.
            auth = self.headers.get("Authorization") or ""
            provided = auth[len("Bearer "):].strip() if auth.startswith("Bearer ") else ""
            if not (
                provided
                and state.token
                and hmac.compare_digest(provided, state.token)
            ):
                raise ApiError(403, "cross_site_request", "cross-site request rejected")
        path = urlsplit(self.path).path.rstrip("/") or "/"
        if path in ("/api/health", "/health") and not mutating:
            return
        auth = self.headers.get("Authorization") or ""
        if not auth.startswith("Bearer ") or not state.token:
            raise ApiError(401, "unauthorized", "local capability token required")
        provided = auth[len("Bearer "):].strip()
        if not provided or not hmac.compare_digest(provided, state.token):
            raise ApiError(401, "unauthorized", "invalid capability token")
        if mutating:
            declared_length = int(self.headers.get("Content-Length") or 0)
            if declared_length > MAX_BODY_BYTES:
                raise ApiError(400, "invalid_body", "invalid body size")
            if declared_length > 0:
                content_type = (self.headers.get("Content-Type") or "").split(";")[0].strip().lower()
                if content_type != "application/json":
                    raise ApiError(415, "unsupported_media_type", "application/json required")

    # -- plumbing ---------------------------------------------------------

    def _json(self, status: int, payload: Any, *, extra_headers: dict[str, str] | None = None) -> None:
        if isinstance(payload, dict) and "contractVersion" not in payload:
            payload = {"contractVersion": CONTRACT_VERSION, **payload}
        payload = scrub_secrets(payload, self.state.secrets())
        body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        origin = self.headers.get("Origin")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("X-QioQio-Contract", str(CONTRACT_VERSION))
        if origin and origin_allowed(origin, self.state.server_port):
            # Exact-origin echo only; a wildcard is never emitted.
            self.send_header("Access-Control-Allow-Origin", origin)
            self.send_header("Vary", "Origin")
        for key, value in (extra_headers or {}).items():
            self.send_header(key, value)
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, OSError):
            pass

    def _error(self, exc: ApiError) -> None:
        payload: dict[str, Any] = {"error": exc.error}
        if exc.detail:
            payload["detail"] = exc.detail
        self._json(exc.status, payload)

    def _body(self) -> dict[str, Any]:
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = 0
        if length < 0 or length > MAX_BODY_BYTES:
            raise ApiError(400, "invalid_body", "invalid body size")
        raw = self.rfile.read(length) if length else b""
        if not raw:
            return {}
        try:
            data = json.loads(raw.decode("utf-8"))
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            raise ApiError(400, "invalid_body", f"malformed JSON: {exc}") from exc
        if not isinstance(data, dict):
            raise ApiError(400, "invalid_body", "expected a JSON object")
        return data

    def _dispatch(self, handler, *args: Any, mutating: bool = False) -> None:
        try:
            self._gate(mutating=mutating)
            handler(*args)
        except ApiError as exc:
            self._error(exc)
        except ValueError as exc:
            self._json(400, {"error": str(exc)})
        except (SupervisorError, SystemProxyError) as exc:
            error = "external_change" if isinstance(exc, ExternalProxyChange) else "operation_failed"
            self._json(409, {"error": error, "detail": str(exc)[:300]})
        except Exception as exc:  # noqa: BLE001
            self._json(500, {"error": str(exc)[:300]})

    # -- verbs ------------------------------------------------------------

    def do_OPTIONS(self) -> None:  # noqa: N802
        origin = self.headers.get("Origin")
        if origin and origin_allowed(origin, self.state.server_port):
            body = b""
            self.send_response(204)
            self.send_header("Content-Length", "0")
            self.send_header("Access-Control-Allow-Origin", origin)
            self.send_header("Vary", "Origin")
            self.send_header("Access-Control-Allow-Methods", "GET, POST, PUT, PATCH, OPTIONS")
            self.send_header("Access-Control-Allow-Headers", "Authorization, Content-Type")
            self.send_header("Access-Control-Max-Age", "600")
            self.send_header("Connection", "close")
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, OSError):
                pass
            return
        self._error(ApiError(403, "forbidden_origin", "origin not allowed"))

    def do_GET(self) -> None:  # noqa: N802
        self._dispatch(self._handle_get)

    def _handle_get(self) -> None:
        path = urlsplit(self.path).path.rstrip("/") or "/"
        if path == "/api/events":
            # Contract §3.12: text/event-stream; frames are written directly,
            # so this runs outside the normal JSON plumbing (the security
            # gate in _dispatch has already run).
            self._handle_events_sse()
            return
        if path in ("/api/health", "/health"):
            status = self.state.supervisor.status()
            self._json(
                200,
                {
                    "status": "ok" if status.get("health", {}).get("frontend") else "degraded",
                    "service": "agent-router-control",
                    "pid": os.getpid(),
                    "checked_at": time.time(),
                    "summary": status,
                },
            )
            return
        if path == "/api/status":
            payload = self.state.supervisor.status()
            runtime_status = getattr(self.state.supervisor, "runtime_status", None)
            if callable(runtime_status):
                runtime = runtime_status()
                payload["runtime"] = runtime
                # Contract §3.1: canonical RuntimeStatus fields live at the
                # TOP level next to the legacy keys (stage-7 UI reads them
                # directly).  The legacy "upstream" string is preserved under
                # "upstreamUrl"; the canonical upstream object takes the name.
                for key in (
                    "gateway",
                    "frontend",
                    "socks",
                    "mitm",
                    "systemProxy",
                    "internet",
                    "watchdog",
                    "phase",
                    "contractVersion",
                ):
                    payload[key] = runtime.get(key)
                payload["upstreamUrl"] = payload.get("upstream")
                payload["upstream"] = runtime.get("upstream")
            self._json(200, payload)
            return
        if path == "/api/daemon/health":
            # Onboarding §3.13: RuntimeStatus + live port-conflict detection.
            runtime_status = getattr(self.state.supervisor, "runtime_status", None)
            if not callable(runtime_status):
                self._json(404, {"error": "not_found"})
                return
            runtime = runtime_status()
            config, _ = load_qioqio_config()
            ports = config.ports.to_dict()
            occupied = conflict_ports({name: ports[name] for name in config.ports.SERVICE_PORTS})
            runtime["conflicts"] = occupied
            self._json(200, runtime)
            return
        if path == "/api/requests":
            query = urlsplit(self.path).query
            params = {key: values[0] for key, values in parse_qs(query).items()}
            try:
                page = self.state.requests.query(
                    limit=int(params.get("limit") or 200),
                    since_id=params.get("sinceId"),
                    agent_id=params.get("agentId"),
                    endpoint_id=params.get("endpointId"),
                    status=params.get("status"),
                    modified_only=params.get("modifiedOnly") in ("1", "true", "True"),
                    q=params.get("q"),
                )
            except ValueError as exc:
                raise ApiError(400, "invalid_query", str(exc)) from exc
            self._json(200, page)
            return
        if path.startswith("/api/requests/"):
            request_id = unquote(path[len("/api/requests/"):])
            record = self.state.requests.get(request_id)
            if record is None:
                self._json(404, {"error": "not_found"})
            else:
                self._json(200, record)
            return
        if path == "/api/usage":
            params = {key: values[0] for key, values in parse_qs(urlsplit(self.path).query).items()}
            try:
                from_ms = int(params["from"]) if params.get("from") else None
                to_ms = int(params["to"]) if params.get("to") else None
            except ValueError as exc:
                raise ApiError(400, "invalid_query", "from/to must be epoch ms") from exc
            self._json(200, self.state.requests.usage(group_by=params.get("groupBy") or "agent", from_ms=from_ms, to_ms=to_ms))
            return
        if path == "/api/diagnostics/events":
            query = urlsplit(self.path).query
            params = {key: values[0] for key, values in parse_qs(query).items()}
            try:
                limit = int(params.get("limit") or 100)
            except ValueError as exc:
                raise ApiError(400, "invalid_query", "limit must be an integer") from exc
            self._json(200, self.state.diagnostics.query(limit=limit, level=params.get("level")))
            return
        if path == "/api/settings":
            self._json(200, self.state.settings_view())
            return
        if path == "/api/ingress":
            self._json(200, {"ingress": self.state.ingress_view()})
            return
        if path == "/api/models/catalog":
            self._catalog_get()
            return
        if path == "/api/config":
            self._json(200, self._config_payload())
            return
        if path == "/api/recovery":
            journal = getattr(self.state.supervisor, "journal", None)
            if journal is None:
                self._json(404, {"error": "not_found"})
                return
            payload = journal.load() or {}
            events: list[dict[str, Any]] = []
            phase = str(payload.get("phase") or "")
            if phase:
                # One real snapshot event from the journal content (§1.11);
                # the full event history lives in /api/events (recovery.phase).
                events.append(
                    {
                        "id": f"rec-{_ms(payload.get('updatedAt') or payload.get('preparedAt') or time.time())}",
                        "at": _ms(payload.get("updatedAt") or payload.get("preparedAt") or time.time()),
                        "phase": phase,
                        "journalPath": str(journal.path),
                    }
                )
            self._json(
                200,
                {
                    "journalPath": str(journal.path),
                    "journal": payload,
                    "stale": journal.is_stale(),
                    "events": events,
                },
            )
            return
        if path == "/api/proxy/current":
            self._proxy_current()
            return
        if path == "/api/proxy/backup":
            self._proxy_backup()
            return
        if path == "/api/discovery":
            self._json(200, {"applications": self.state.discovery.list(self.state.policy)})
            return
        if path.startswith("/api/applications/"):
            app_id = unquote(path[len("/api/applications/"):])
            record = self.state.discovery.get(app_id, self.state.policy)
            if record is None:
                self._json(404, {"error": "application_not_found"})
            else:
                self._json(200, {"application": record})
            return
        if path == "/api/bypass":
            self._json(200, self.state.policy.bypass_snapshot())
            return
        if path == "/api/agents/unknown":
            # Stage 6 (contract §3.3): sources without a stable identity stay
            # Unknown until the user converts or ignores them.
            self._json(200, self.state.discovery.unknown_processes())
            return
        if path == "/api/endpoints":
            snapshot = self.state.registry.snapshot()
            snapshot.setdefault("version", 1)
            self._json(200, snapshot)
            return
        if path == "/api/models":
            self._json(200, self.state.models.snapshot())
            return
        if path == "/api/launch":
            self._json(200, {"sessions": self.state.launcher.sessions()})
            return
        if path == "/api/rules":
            # Stage 4 (contract §3.7): the ordered rule set is the same data
            # the homepage quick strategies upsert into (ARCH §6).
            store = self.state.rules
            if store is None:
                self._json(200, {"rules": [], "defaultAction": {"kind": "keep"}})
                return
            rules = [rule.to_dict() for rule in store.ordered_rules()]
            default = store.default_action()
            rules.append(
                {
                    "id": "default",
                    "name": "Default rule",
                    "enabled": True,
                    "origin": "default",
                    "order": 10**9,
                    "match": {"app": "", "endpoint": "", "model": "", "process": ""},
                    "action": default.to_dict(),
                    "hits24h": 0,
                }
            )
            self._json(200, {"rules": rules, "defaultAction": default.to_dict()})
            return
        if path == "/api/providers":
            # Stage 4 (contract §3.8): metadata only — keyStored boolean and
            # keyUpdatedAt, never key material (ARCH §10).
            self._json(200, self.state.providers.snapshot())
            return
        if path == "/api/policy":
            store = self.state.rules
            self._json(
                200,
                {
                    "rulesPath": str(store.path) if store is not None else "",
                    "rules": [rule.to_dict() for rule in store.ordered_rules()] if store is not None else [],
                    "defaultAction": store.default_action().to_dict() if store is not None else {"kind": "keep"},
                    "bypass": self.state.policy.snapshot(),
                    "adapters": {
                        name: capability.to_dict()
                        for name, capability in ADAPTER_CAPABILITIES.items()
                    },
                },
            )
            return
        if path.startswith("/api/launch/") and path.endswith("/events"):
            # Stage 3: session lifecycle events (JSON ring; SSE aggregation
            # is contract §3.12 and lands with the event pipeline).
            session_id = unquote(path.split("/")[-2])
            if self.state.launcher.session(session_id) is None:
                self._json(404, {"error": "not_found"})
                return
            self._json(200, {"events": self.state.launcher.recent_events(session_id)})
            return
        if path.startswith("/api/launch/"):
            session_id = unquote(path.split("/")[-1])
            session = self.state.launcher.session(session_id)
            if session is None:
                self._json(404, {"error": "not_found"})
            else:
                self._json(200, session)
            return
        self._json(404, {"error": "not_found"})

    def _handle_events_sse(self) -> None:
        """GET /api/events — RuntimeEvent stream (contract §3.12).

        * ``event: runtime`` frames with monotonic ``id:`` for Last-Event-ID
          replay;
        * ``: ping`` heartbeat comments every ≤15s;
        * optional ``?types=a,b`` filter;
        * the stream ends when the client disconnects (detected on the next
          write) or the daemon shuts down.
        """
        state = self.state
        params = {key: values[0] for key, values in parse_qs(urlsplit(self.path).query).items()}
        type_filter = {item for item in (params.get("types") or "").split(",") if item}
        try:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Connection", "close")
            self.send_header("X-Accel-Buffering", "no")
            self.end_headers()
            self.wfile.write(b"retry: 3000\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            self.close_connection = True
            return

        event_queue = state.event_bus.subscribe()
        last_sent = 0
        # Defense in depth: SSE frames pass through the same secret scrubber
        # as every _json response — a future publisher that leaks a token into
        # a payload must not turn /api/events into a secret echo channel.
        secrets = state.secrets()
        try:
            backlog = state.event_bus.replay_after(self.headers.get("Last-Event-ID"))
            for event in backlog:
                if type_filter and event.get("type") not in type_filter:
                    continue
                self.wfile.write(
                    sse_frame(scrub_secrets(event, secrets)).encode("utf-8")
                )
                last_sent = max(last_sent, _event_seq(event.get("id", "")))
            self.wfile.flush()
            while not state.shutdown_requested.is_set():
                try:
                    event = event_queue.get(timeout=15.0)
                except Empty:
                    self.wfile.write(b": ping\n\n")
                    self.wfile.flush()
                    continue
                seq = _event_seq(str(event.get("id") or ""))
                if seq <= last_sent:
                    continue  # already delivered via the replay backlog
                if type_filter and event.get("type") not in type_filter:
                    continue
                self.wfile.write(
                    sse_frame(scrub_secrets(event, secrets)).encode("utf-8")
                )
                self.wfile.flush()
                last_sent = seq
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass
        finally:
            state.event_bus.unsubscribe(event_queue)
            self.close_connection = True

    def _catalog_get(self) -> None:
        models = self.state.models.snapshot()
        allowed = [str(item) for item in models.get("allowed_models") or []]
        default_provider = str((models.get("default") or {}).get("provider") or "mock")
        rows = load_model_catalog(default_provider, allowed)
        self._json(200, {"version": 1, "models": rows})

    def _config_payload(self) -> dict[str, Any]:
        config, notes = load_qioqio_config()
        running = bool(getattr(self.state.supervisor, "_started", False))
        return {
            "schemaVersion": config.schema_version,
            "configPath": str(qioqio_config_file()),
            "ports": config.ports.to_dict(),
            # Canonical §3.1 shape (upstream object); the legacy string stays
            # as upstreamUrl for existing consumers.
            "upstream": {"url": config.ports.upstream},
            "upstreamUrl": config.ports.upstream,
            "ingress": self.state.ingress_view(),
            "launchAtLogin": config.launch_at_login,
            "security": {
                "launchAllowlist": list(config.launch_allowlist),
                "rateLimitPerMinute": config.rate_limit_per_minute,
            },
            "running": running,
            "migrationNotes": notes,
        }

    def do_PATCH(self) -> None:  # noqa: N802
        self._dispatch(self._handle_patch, mutating=True)

    def _handle_patch(self) -> None:
        path = urlsplit(self.path).path.rstrip("/") or "/"
        if path == "/api/config":
            self._patch_config()
            return
        if path == "/api/settings":
            body = self._body()
            try:
                self.state.settings_store.patch(body)
                if "launchAtLogin" in body:
                    # Login-at-launch is a system intent: it lives in the
                    # product config next to the ports (§3.11).
                    config, _ = load_qioqio_config()
                    config.launch_at_login = bool(body["launchAtLogin"])
                    save_qioqio_config(config)
            except ValueError as exc:
                raise ApiError(400, "invalid_settings", str(exc)) from exc
            self._json(200, self.state.settings_view())
            return
        if path.startswith("/api/ingress/"):
            self._patch_ingress(unquote(path[len("/api/ingress/"):]))
            return
        if path == "/api/models/catalog":
            body = self._body()
            rows = body.get("models")
            if not isinstance(rows, list):
                raise ApiError(400, "invalid_body", "models must be a list")
            models = self.state.models.snapshot()
            allowed = [str(item) for item in models.get("allowed_models") or []]
            default_provider = str((models.get("default") or {}).get("provider") or "mock")
            try:
                merged, new_allowed = patch_model_catalog(
                    rows,
                    default_provider=default_provider,
                    allowed_models=allowed,
                )
            except ValueError as exc:
                raise ApiError(400, "invalid_body", str(exc)) from exc
            # Keep the routing allowlist in sync with catalog enabled flags so
            # the gateway honors the same source of truth.
            models["allowed_models"] = new_allowed
            self.state.models.write(models)
            self._json(200, {"version": 1, "models": merged})
            return
        if path.startswith("/api/rules/"):
            self._patch_rule(unquote(path[len("/api/rules/"):]))
            return
        if path.startswith("/api/endpoints/"):
            # Contract §3.5: partial update of one registry entry.
            endpoint_id = unquote(path[len("/api/endpoints/"):])
            body = self._body()
            if not isinstance(body, dict) or not body:
                raise ApiError(400, "invalid_body", "expected a non-empty patch object")
            allowed = {"provider", "hosts", "ports", "protocols", "adapter", "routes", "enabled"}
            unknown = sorted(set(body) - allowed)
            if unknown:
                raise ApiError(400, "invalid_body", f"unknown endpoint fields: {unknown}")
            rows = self._endpoint_file_rows()
            for row in rows:
                if str(row.get("id") or "") == endpoint_id:
                    row.update({key: body[key] for key in body if key in allowed})
                    try:
                        self.state.registry.write({"endpoints": rows})
                    except ValueError as exc:
                        raise ApiError(400, "invalid_body", str(exc)) from exc
                    self._json(200, row)
                    return
            self._json(404, {"error": "not_found", "detail": f"endpoint not found: {endpoint_id}"})
            return
        if path.startswith("/api/bypass/"):
            # Contract §3.6 lists PATCH/DELETE /api/bypass/{id}, but the
            # bypass store does not persist stable rule ids yet (ids are
            # content-derived at snapshot time).  Refuse explicitly instead
            # of silently 404ing; tracked in KNOWN-LIMITATIONS.
            raise ApiError(
                409,
                "not_implemented",
                "per-rule bypass PATCH/DELETE needs stable id persistence; use PUT /api/bypass",
            )
        if path.startswith("/api/providers/"):
            provider_id = unquote(path[len("/api/providers/"):])
            body = self._body()
            updated = self.state.providers.patch(provider_id, body)
            if updated is None:
                self._json(404, {"error": "provider_not_found"})
                return
            snapshot = self.state.providers.snapshot()
            view = next(item for item in snapshot["providers"] if item["id"] == updated.id)
            self._json(200, view)
            return
        if not path.startswith("/api/applications/"):
            self._json(404, {"error": "not_found"})
            return
        app_id = unquote(path.split("/")[-1])
        body = self._body()
        record = self.state.discovery.get(app_id, self.state.policy)
        if record is None:
            self._json(404, {"error": "application_not_found"})
            return
        stable_key = str(record.get("stableKey") or "")
        if not stable_key:
            self._json(400, {"error": "application_has_no_stable_identity"})
            return
        if "strategy" in body:
            # Stage 4 (contract §3.3): canonical five-strategy quick policy.
            # inherit deletes the agent rule; route/keep/passthrough/bypass
            # upsert the origin=agent rule (ARCH §6: same data as /api/rules).
            strategy = body["strategy"]
            if isinstance(strategy, str):
                strategy = {"kind": strategy}
            if not isinstance(strategy, dict):
                raise ApiError(400, "invalid_strategy", "strategy must be an object")
            if str(strategy.get("kind") or "") == "bypass" and not application_bypass_available(
                _record_identity(record)
            ):
                # Stage 6 (ARCH §5): an application-level bypass is only
                # realizable through an env-controlled launch session.  The
                # evaluator would honestly degrade it to passthrough; refusing
                # the write with the reason keeps the UI from offering a
                # control that cannot do what it says.
                raise ApiError(409, "bypass_unavailable_for_ingress", BYPASS_UNAVAILABLE_NOTE)
            self.state.policy.set_application_strategy(stable_key, strategy)
            current_rule = self.state.policy.rules_store.agent_rule(stable_key)
            self._apply_application_metadata(app_id, body)
            updated = self.state.discovery.get(app_id, self.state.policy)
            self._json(
                200,
                {"application": updated, "rule": current_rule.to_dict() if current_rule else None},
            )
            return
        if any(key in body for key in ("pinned", "hiddenFromDock", "name", "kind")):
            # Stage 7 UI contract extension (confirmed here): registry UI
            # metadata mutations on the same endpoint.
            self._apply_application_metadata(app_id, body)
            updated = self.state.discovery.get(app_id, self.state.policy)
            self._json(200, {"application": updated})
            return
        policy_name = str(body.get("policy") or "")
        self.state.policy.set_application_policy(stable_key, policy_name)
        self._apply_application_metadata(app_id, body)
        updated = self.state.discovery.get(app_id, self.state.policy)
        self._json(200, {"application": updated})

    def _apply_application_metadata(self, app_id: str, body: dict[str, Any]) -> None:
        patch = {
            key: body[key]
            for key in ("pinned", "hiddenFromDock", "name", "kind")
            if key in body and body[key] is not None
        }
        if not patch:
            return
        kind = patch.get("kind")
        if kind is not None and kind not in ("app", "cli", "custom", "unknown"):
            raise ApiError(400, "invalid_kind", "kind must be app|cli|custom|unknown")
        self.state.discovery.set_metadata(app_id, patch)

    def _patch_ingress(self, mode: str) -> None:
        """PATCH /api/ingress/{mode} {enabled} — per-mode intent (§3.2).

        system_proxy applies/restores the real system proxy through the same
        transaction the takeover button uses; other modes persist intent only
        (cli_wrapper activation is shim install, console_launch is a live
        session).  network_extension is read-only this round (ARCH §3).
        """
        if mode not in ("system_proxy", "cli_wrapper", "console_launch", "network_extension"):
            raise ApiError(404, "not_found", f"unknown ingress mode: {mode}")
        if mode == "network_extension":
            raise ApiError(409, "not_available", "network extension is read-only in this milestone")
        body = self._body()
        enabled = bool(body.get("enabled"))
        supervisor = self.state.supervisor
        if mode == "system_proxy":
            runtime = supervisor.runtime_status()
            phase = str(runtime.get("phase") or "stopped")
            if enabled and phase not in ("applied", "active"):
                # Real takeover is the explicit user action this endpoint is;
                # it reuses the journaled transaction (snapshot→apply→verify).
                transaction = getattr(supervisor, "takeover_transaction", None)
                if not callable(transaction):
                    raise ApiError(500, "takeover_unsupported")
                transaction(dry_run=False)
            elif not enabled and phase in ("applied", "active"):
                restore = getattr(supervisor, "restore_proxy", None)
                if callable(restore):
                    restore()
        self.state.settings_store.set_ingress_intent(mode, enabled)
        self._json(200, self.state.ingress_view())

    def _patch_rule(self, rule_id: str) -> None:
        store = self.state.rules
        if store is None:
            self._json(404, {"error": "not_found"})
            return
        body = self._body()
        updated = store.update_rule(rule_id, body)
        if updated is None:
            self._json(404, {"error": "rule_not_found"})
            return
        if store.rule(rule_id) is None:
            # inherit on an origin=agent rule deleted it (ARCH §6)
            self._json(200, {"rule": None, "deleted": True})
            return
        self._json(200, {"rule": updated.to_dict()})

    def _patch_config(self) -> None:
        body = self._body()
        config, _ = load_qioqio_config()
        ports_dict = config.ports.to_dict()
        if "ports" in body:
            if not isinstance(body["ports"], dict):
                raise ApiError(400, "invalid_config", "ports must be an object")
            allowed = set(PortsConfig.SERVICE_PORTS) | {
                "socksEnabled",
                "launchPool",
                "upstream",
            }
            unknown = set(body["ports"]) - allowed
            if unknown:
                raise ApiError(400, "invalid_config", f"unknown port fields: {sorted(unknown)}")
            ports_dict.update(body["ports"])
        new_ports = PortsConfig.from_dict(ports_dict)
        try:
            new_ports.validate()
        except ValueError as exc:
            raise ApiError(400, "invalid_config", str(exc)) from exc
        # Live conflict detection before anything is written.
        changed = {
            name: getattr(new_ports, name)
            for name in PortsConfig.SERVICE_PORTS
            if getattr(new_ports, name) != getattr(config.ports, name)
        }
        if changed:
            for name, port in changed.items():
                if not _port_free(port):
                    raise ApiError(409, "port_conflict", f"{name} port {port} is in use")
            if getattr(self.state.supervisor, "_started", False):
                raise ApiError(
                    409,
                    "restart_required",
                    f"stop the daemon before changing service ports {sorted(changed)}",
                )
        if "launchAtLogin" in body:
            config.launch_at_login = bool(body["launchAtLogin"])
        security = body.get("security")
        if security is not None:
            if not isinstance(security, dict):
                raise ApiError(400, "invalid_config", "security must be an object")
            if "launchAllowlist" in security:
                allowlist = security["launchAllowlist"]
                if not isinstance(allowlist, list) or not all(isinstance(i, str) for i in allowlist):
                    raise ApiError(400, "invalid_config", "launchAllowlist must be a list of strings")
                config.launch_allowlist = allowlist
            if "rateLimitPerMinute" in security:
                try:
                    config.rate_limit_per_minute = max(10, int(security["rateLimitPerMinute"]))
                except (TypeError, ValueError) as exc:
                    raise ApiError(400, "invalid_config", "rateLimitPerMinute must be an integer") from exc
        config.ports = new_ports
        config.schema_version = max(config.schema_version, 1)
        save_qioqio_config(config)
        self.state.config = config
        self.state.rate_limiter = RateLimiter(config.rate_limit_per_minute)
        self._json(200, self._config_payload())

    def do_PUT(self) -> None:  # noqa: N802
        self._dispatch(self._handle_put, mutating=True)

    def _handle_put(self) -> None:
        path = urlsplit(self.path).path.rstrip("/") or "/"
        if path == "/api/endpoints":
            body = self._body()
            self.state.registry.write(body)
            snapshot = self.state.registry.snapshot()
            snapshot.setdefault("version", 1)
            self._json(200, snapshot)
            return
        if path == "/api/bypass":
            body = self._body()
            if not isinstance(body, dict):
                raise ApiError(400, "invalid_body", "expected a bypass snapshot object")
            globals_list = body.get("global") if isinstance(body.get("global"), list) else []
            endpoint_rows = body.get("endpoints") if isinstance(body.get("endpoints"), list) else []
            try:
                self.state.policy.set_bypass_config(
                    global_hosts=[str(item) for item in globals_list],
                    endpoint_rules=endpoint_rows,
                )
            except ValueError as exc:
                raise ApiError(400, "invalid_body", str(exc)) from exc
            apps = body.get("apps") if isinstance(body.get("apps"), list) else []
            legacy_map = {"bypass": "bypass_all", "keep": "inherit", "route": "inherit"}
            for row in apps:
                if not isinstance(row, dict) or not row.get("appStableKey"):
                    continue
                self.state.policy.set_application_policy(
                    str(row["appStableKey"]),
                    legacy_map.get(str(row.get("policy") or "bypass"), "bypass_all"),
                )
            self._json(200, self.state.policy.bypass_snapshot())
            return
        if path == "/api/models":
            body = self._body()
            self.state.models.write(body)
            self._json(200, self.state.models.snapshot())
            return
        if path.startswith("/api/providers/") and path.endswith("/key"):
            # Key material travels in the request body only; it is written to
            # the KeyStore (macOS Keychain in production) and never echoed,
            # persisted to config or logged.  204 on success (contract §3.8).
            provider_id = unquote(path[len("/api/providers/"):-len("/key")])
            body = self._body()
            key = str(body.get("key") or "")
            if not key:
                self._json(400, {"error": "key_required"})
                return
            try:
                self.state.providers.set_key(provider_id, key)
            except KeyError:
                self._json(404, {"error": "provider_not_found"})
                return
            self.send_response(204)
            self.send_header("Content-Length", "0")
            self.send_header("Connection", "close")
            self.end_headers()
            return
        self._json(404, {"error": "not_found"})

    def do_DELETE(self) -> None:  # noqa: N802
        self._dispatch(self._handle_delete, mutating=True)

    def _handle_delete(self) -> None:
        path = urlsplit(self.path).path.rstrip("/") or "/"
        if path.startswith("/api/rules/"):
            store = self.state.rules
            rule_id = unquote(path[len("/api/rules/"):])
            if store is None:
                self._json(404, {"error": "not_found"})
                return
            # Deleting the origin=agent rule is the `inherit` semantics (ARCH §6).
            removed = store.delete_rule(rule_id)
            if removed is None:
                self._json(404, {"error": "rule_not_found"})
                return
            self._json(200, {"ok": True, "deleted": removed.to_dict()})
            return
        if path.startswith("/api/providers/") and path.endswith("/key"):
            provider_id = unquote(path[len("/api/providers/"):-len("/key")])
            if self.state.providers.get(provider_id) is None:
                self._json(404, {"error": "provider_not_found"})
                return
            self.state.providers.delete_key(provider_id)
            self.send_response(204)
            self.send_header("Content-Length", "0")
            self.send_header("Connection", "close")
            self.end_headers()
            return
        if path.startswith("/api/providers/"):
            provider_id = unquote(path[len("/api/providers/"):])
            if not self.state.providers.delete(provider_id):
                self._json(404, {"error": "provider_not_found"})
                return
            self._json(200, {"ok": True})
            return
        if path.startswith("/api/endpoints/"):
            # Contract §3.5: custom entries are deletable, built-ins 409.
            endpoint_id = unquote(path[len("/api/endpoints/"):])
            builtin_ids = {str(item.get("id")) for item in DEFAULT_DATA["endpoints"]}
            if endpoint_id in builtin_ids:
                raise ApiError(409, "builtin_endpoint", "built-in endpoints cannot be deleted")
            rows = self._endpoint_file_rows()
            remaining = [row for row in rows if str(row.get("id") or "") != endpoint_id]
            if len(remaining) == len(rows):
                self._json(404, {"error": "not_found", "detail": f"endpoint not found: {endpoint_id}"})
                return
            try:
                self.state.registry.write({"endpoints": remaining})
            except ValueError as exc:
                raise ApiError(400, "invalid_body", str(exc)) from exc
            self._json(200, {"ok": True, "deleted": endpoint_id})
            return
        self._json(404, {"error": "not_found"})

    def _endpoint_file_rows(self) -> list[dict[str, Any]]:
        """Raw registry rows (defaults materialized when no file exists yet)."""
        data = read_json(self.state.registry.path, None)
        rows = data.get("endpoints") if isinstance(data, dict) else None
        if not isinstance(rows, list) or not rows:
            rows = DEFAULT_DATA["endpoints"]
        return [dict(item) for item in rows if isinstance(item, dict)]

    def do_POST(self) -> None:  # noqa: N802
        self._dispatch(self._handle_post, mutating=True)

    def _handle_post(self) -> None:
        path = urlsplit(self.path).path.rstrip("/") or "/"
        if path == "/api/onboarding/env-check":
            self._onboarding_env_check()
            return
        if path == "/api/onboarding/backup":
            self._onboarding_backup()
            return
        if path == "/api/onboarding/provider":
            self._onboarding_provider()
            return
        if path == "/api/gateway/test-request":
            body = self._body()
            # Probe the LIVE gateway port (CLI flags may have moved it off the
            # config default); the probe only ever talks to our local mock
            # gateway on loopback — never a real provider.
            options = getattr(self.state.supervisor, "options", None)
            gateway_port = getattr(options, "gateway_port", None) or load_qioqio_config()[0].ports.gateway
            model = str(body.get("model") or "")
            result = gateway_probe(int(gateway_port), model or "mock-fast")
            self._json(200, result)
            return
        if path == "/api/diagnostics/checks":
            body = self._body()
            only = body.get("checks") if isinstance(body.get("checks"), list) else None
            self._diagnostics_checks(only)
            return
        if path.startswith("/api/agents/unknown/"):
            # Stage 6 (contract §3.3): convert an unknown source into a named
            # agent or ignore it.  Unknown sources are never auto-promoted by
            # traffic alone (task C).
            parts = path.split("/")
            if len(parts) >= 6:
                unknown_id = unquote(parts[4])
                action = parts[5]
                record = self.state.discovery.get(unknown_id, self.state.policy)
                if record is None or not is_diagnostic_stable_key(
                    str(record.get("stableKey") or "")
                ):
                    self._json(404, {"error": "unknown_process_not_found"})
                    return
                if action == "ignore":
                    # Body is optional for backward compatibility (defaults to
                    # ignore=True); {"ignored": false} is the explicit
                    # un-ignore action the UI「取消忽略」button calls.
                    body = self._body()
                    ignored = body.get("ignored")
                    self.state.discovery.ignore(
                        unknown_id, ignored=bool(ignored) if ignored is not None else True
                    )
                    self._json(200, {"ok": True})
                    return
                if action == "convert":
                    body = self._body()
                    updated = self.state.discovery.convert(
                        unknown_id,
                        name=str(body.get("name"))[:120] if body.get("name") else None,
                        kind=str(body.get("kind")) if body.get("kind") else None,
                        policy=self.state.policy,
                    )
                    self._json(200, {"application": updated})
                    return
                self._json(404, {"error": "not_found"})
                return
        if path in ("/api/rules", "/api/rules/reorder"):
            store = self.state.rules
            if store is None:
                self._json(404, {"error": "not_found"})
                return
            body = self._body()
            if "ids" in body or path == "/api/rules/reorder":
                # The UI sends the full displayed order including the synthetic
                # "default" row; the store only owns the real rules, so the
                # synthetic id is dropped here and stays pinned last (§3.7).
                ids = [str(item) for item in body["ids"] if str(item) != "default"]
                reordered = store.reorder(ids)
                self._json(200, {"rules": [rule.to_dict() for rule in reordered]})
                return
            rule = RoutingRule.from_dict(body)
            created = store.add_rule(rule)
            self._json(201, {"rule": created.to_dict()})
            return
        if path == "/api/rules/dry-run":
            # Contract §3.7: same canonical evaluator as the data plane,
            # evaluated for both phases, no side effects.
            body = self._body()
            host = str(body.get("host") or "").strip()
            if not host:
                raise ApiError(400, "invalid_body", "host is required")
            try:
                port = int(body.get("port") or 443)
            except (TypeError, ValueError) as exc:
                raise ApiError(400, "invalid_body", "port must be an integer") from exc
            evaluator = getattr(self.state.policy, "_evaluator", None)
            if evaluator is None:
                raise ApiError(409, "evaluator_unavailable", "policy has no canonical evaluator")
            app = (
                app_from_stable_key(str(body.get("appStableKey") or ""))
                if body.get("appStableKey")
                else AppIdentity()
            )
            result = evaluator.dry_run(
                self.state.registry,
                host=host,
                port=port,
                app=app,
                path=str(body.get("path") or ""),
                method=str(body.get("method") or "POST"),
                websocket=bool(body.get("websocket")),
                ingress_mode=str(body.get("ingressMode") or "system_proxy"),
            )
            self._json(200, result)
            return
        if path == "/api/providers":
            body = self._body()
            provider = self.state.providers.upsert(body)
            snapshot = self.state.providers.snapshot()
            created = next(item for item in snapshot["providers"] if item["id"] == provider.id)
            self._json(201, created)
            return
        if path.startswith("/api/providers/") and path.endswith("/test"):
            provider_id = unquote(path[len("/api/providers/"):-len("/test")])
            provider = self.state.providers.get(provider_id)
            if provider is None:
                self._json(404, {"error": "provider_not_found"})
                return
            # Metadata-only connectivity probe against the configured baseURL
            # (loopback/mock by default); no provider key is ever read or sent.
            from router.health import http_probe

            started = time.time()
            probe = http_probe(provider.base_url or "http://127.0.0.1:9", timeout=5.0)
            ok = bool(probe.get("ok"))
            payload: dict[str, Any] = {
                "ok": ok,
                # checkedAt is an ISO string (UI ProviderTestResult contract);
                # latencyMs is only present when the probe actually succeeded.
                "checkedAt": datetime.now(timezone.utc).isoformat(),
            }
            if ok:
                payload["latencyMs"] = round((time.time() - started) * 1000, 3)
            else:
                payload["error"] = str(probe.get("error") or "probe_failed")[:300]
            self._json(200, payload)
            return
        if path == "/api/takeover":
            body = self._body()
            self._takeover(bool(body.get("dryRun")), socks=bool(body.get("takeoverSocks")))
            return
        if path == "/api/proxy/restore":
            self._proxy_restore()
            return
        if path == "/api/proxy/retake":
            self._proxy_retake()
            return
        if path == "/api/proxy/conflict/resolve":
            body = self._body()
            self._proxy_conflict_resolve(body)
            return
        if path == "/api/launch":
            body = self._body()
            request = LaunchRequest(
                executable=str(body.get("executable") or ""),
                args=[str(item) for item in body.get("args") or []],
                cwd=str(body["cwd"]) if body.get("cwd") else None,
                environment={
                    str(k): str(v)
                    for k, v in (body.get("environment") or {}).items()
                }
                if isinstance(body.get("environment"), dict)
                else None,
                name=str(body.get("name") or ""),
                # Optional ingress source (contract LaunchSession.source);
                # invalid values fall back to console_launch in launch().
                source=str(body.get("source") or "console_launch"),
            )
            if not request.executable:
                self._json(400, {"error": "executable_required"})
                return
            self._check_launch_allowed(request.executable)
            try:
                session = self.state.launcher.launch(request)
            except LaunchPoolExhausted as exc:
                # Port contract §5: a full launch pool is a 409 state
                # conflict, not a generic 500.
                self._json(409, {"error": "launch_pool_exhausted", "detail": str(exc)[:300]})
                return
            self._json(201, session)
            return
        if path.startswith("/api/launch/") and path.endswith("/stop"):
            session_id = unquote(path.split("/")[-2])
            session = self.state.launcher.stop(session_id)
            if session is None:
                self._json(404, {"error": "not_found"})
            else:
                self._json(200, session)
            return
        if path == "/api/shutdown":
            self.state.shutdown_requested.set()
            self._json(202, {"status": "shutting_down"})
            threading.Thread(target=self.server.shutdown, daemon=True).start()
            return
        self._json(404, {"error": "not_found"})

    def _check_launch_allowed(self, executable: str) -> None:
        """POST /api/launch is a privileged, explicitly restricted operation.

        Fail-closed (contract §D): an empty allowlist denies every launch
        instead of silently allowing any executable.  The product default
        (``DEFAULT_LAUNCH_ALLOWLIST``) covers codex/claude; extend it via
        ``config.json → security.launchAllowlist`` (PATCH /api/config).
        """
        config = self.state.config
        allowlist = config.launch_allowlist if config else list(DEFAULT_LAUNCH_ALLOWLIST)
        if not allowlist:
            raise ApiError(
                403,
                "launch_not_allowed",
                "launchAllowlist is empty (deny-all); add executable paths to "
                "config.json security.launchAllowlist",
            )
        candidates = {Path(item).name: item for item in allowlist}
        candidates.update({item: item for item in allowlist})
        resolved = shutil.which(executable) or ""
        if not resolved and Path(executable).expanduser().is_absolute():
            resolved = str(Path(executable).expanduser())
        if resolved and (resolved in candidates or Path(resolved).name in candidates):
            return
        raise ApiError(
            403,
            "launch_not_allowed",
            "executable is not in the configured launchAllowlist",
        )

    def _onboarding_env_check(self) -> None:
        """POST /api/onboarding/env-check (contract §3.13) — all read-only."""
        import platform

        manager = getattr(self.state.supervisor, "manager", None)
        helper = getattr(manager, "helper", None)
        existing: dict[str, Any] = {}
        if helper is not None and helper.exists():
            try:
                existing = self.state.supervisor.manager.snapshot().to_dict()
            except SystemProxyError as exc:
                existing = {"error": str(exc)[:200]}
        else:
            existing = {"error": "scproxy helper not built; current proxy unread"}
        config, _ = load_qioqio_config()
        ports = config.ports.to_dict()
        self._json(
            200,
            {
                "macOS": platform.mac_ver()[0] or platform.platform(),
                "networksetupAvailable": shutil.which("networksetup") is not None,
                "existingProxy": existing,
                "conflictPorts": conflict_ports(
                    {name: ports[name] for name in config.ports.SERVICE_PORTS}
                ),
            },
        )

    def _onboarding_backup(self) -> None:
        """POST /api/onboarding/backup (contract §3.13): a REAL snapshot into
        the recovery journal, immediately marked ``restored`` so it stays a
        backup and never triggers a proxy write-back (orchestrator.stop only
        restores from applied/active phases)."""
        supervisor = self.state.supervisor
        manager = getattr(supervisor, "manager", None)
        journal = getattr(supervisor, "journal", None)
        helper = getattr(manager, "helper", None)
        if journal is None or manager is None:
            self._json(500, {"error": "backup_unsupported"})
            return
        if helper is None or not helper.exists():
            raise ApiError(
                503,
                "helper_not_built",
                "scproxy helper not built yet; run POST /api/takeover or diagnostics first",
            )
        try:
            snapshot = manager.snapshot()
        except SystemProxyError as exc:
            raise ApiError(503, "scproxy_failed", str(exc)[:300]) from exc
        config, _ = load_qioqio_config()
        ports = config.ports
        journal.begin(
            snapshot,
            expected_port=ports.frontend,
            listen_host="127.0.0.1",
            mitm_port=ports.mitm,
            gateway_port=ports.gateway,
            control_port=ports.control,
            upstream=ports.upstream,
            selected_services=["backup"],
            owner_pid=os.getpid(),
            socks_taken_over=False,
            socks_port=0,
        )
        journal.update("restored", backedUpAt=time.time())
        self._json(200, {"snapshotPath": str(journal.path)})

    def _onboarding_provider(self) -> None:
        """POST /api/onboarding/provider (contract §3.13): Provider + optional
        key; the key goes straight into the KeyStore and is never persisted
        with the provider metadata (ARCH §10)."""
        body = self._body()
        provider = body.get("provider")
        if not isinstance(provider, dict):
            raise ApiError(400, "invalid_body", "provider object is required")
        created = self.state.providers.upsert(provider)
        key = str(body.get("key") or "")
        if key:
            try:
                self.state.providers.set_key(created.id, key)
            except KeyError:
                raise ApiError(404, "provider_not_found") from None
        snapshot = self.state.providers.snapshot()
        view = next(item for item in snapshot["providers"] if item["id"] == created.id)
        self._json(201, view)

    def _diagnostics_checks(self, only: list[str] | None) -> None:
        """POST /api/diagnostics/checks (contract §3.10): the real doctor
        probes (ports/dependencies/journal/system-proxy-read/network)."""
        supervisor = self.state.supervisor
        doctor = getattr(supervisor, "doctor", None)
        if not callable(doctor):
            self._json(500, {"error": "checks_unsupported"})
            return
        report = doctor()
        labels = {
            "config_schema": "配置 schema",
            "dependencies": "依赖工具",
            "ports_free": "服务端口占用",
            "runtime_permissions": "运行目录权限",
            "instance": "单实例",
            "recovery_journal": "恢复日志",
            "system_proxy_readable": "系统代理可读",
            "upstream_reachable": "上游可达",
            "internet_reachable": "Internet 可达",
        }
        results = []
        for check in report.get("checks") or []:
            check_id = str(check.get("id") or "")
            if only and check_id not in only:
                continue
            detail = str(check.get("detail") or "")
            results.append(
                {
                    "id": check_id,
                    "ok": bool(check.get("ok")),
                    "level": str(check.get("level") or "info"),
                    "title": labels.get(check_id, check_id or detail[:40] or "检查项"),
                    "detail": detail or None,
                }
            )
        self._json(200, {"results": results, "ok": bool(report.get("ok")), "checkedAt": report.get("checkedAt")})

    def _takeover(self, dry_run: bool, socks: bool = False) -> None:
        supervisor = self.state.supervisor
        transaction = getattr(supervisor, "takeover_transaction", None)
        if not callable(transaction):
            self._json(500, {"error": "takeover_unsupported", "detail": "supervisor does not support takeover"})
            return
        try:
            selected = transaction(dry_run=dry_run, socks=socks)
        except TypeError:
            # Supervisors without stage-5 socks support keep working.
            selected = transaction(dry_run=dry_run)
        if dry_run:
            # Contract §3.2 TakeoverResult(dryRun=true): live port conflicts
            # (port map §1 table) + a preview of what would be applied.
            config, _ = load_qioqio_config()
            ports = config.ports.to_dict()
            occupied = conflict_ports({name: ports[name] for name in config.ports.SERVICE_PORTS})
            options = getattr(supervisor, "options", None)
            preview = {
                "listenHost": getattr(options, "listen_host", "127.0.0.1"),
                "frontendPort": getattr(options, "listen_port", ports.get("frontend")),
                "mitmPort": getattr(options, "mitm_port", ports.get("mitm")),
                "gatewayPort": getattr(options, "gateway_port", ports.get("gateway")),
                "socksPort": getattr(options, "socks_port", ports.get("socks")),
                "socks": socks,
                "services": selected,
                "upstream": getattr(supervisor, "upstream", None),
            }
            self._json(200, {"dryRun": True, "services": selected, "conflicts": occupied, "preview": preview})
            return
        runtime = supervisor.runtime_status()
        self._json(200, {"systemProxy": runtime.get("systemProxy"), "phase": runtime.get("phase")})

    def _proxy_restore(self) -> None:
        supervisor = self.state.supervisor
        restore = getattr(supervisor, "restore_proxy", None)
        if not callable(restore):
            self._json(500, {"error": "restore_unsupported"})
            return
        result = restore()
        self._json(
            200,
            {
                "restored": bool(result.get("restored")),
                "network": result.get("network"),
                "phase": result.get("phase"),
                "conflict": bool(result.get("conflict")),
            },
        )

    def _proxy_retake(self) -> None:
        """Retry takeover (contract §3.2 POST /api/proxy/retake)."""
        supervisor = self.state.supervisor
        transaction = getattr(supervisor, "takeover_transaction", None)
        if not callable(transaction):
            self._json(500, {"error": "takeover_unsupported"})
            return
        try:
            selected = transaction(start_watchdog=True)
        except TypeError:
            selected = transaction()
        runtime = supervisor.runtime_status()
        self._json(
            200,
            {
                "services": selected,
                "systemProxy": runtime.get("systemProxy"),
                "phase": runtime.get("phase"),
            },
        )

    def _proxy_conflict_resolve(self, body: dict[str, Any]) -> None:
        """Stage-5 §B: the three explicit options after an external change."""
        supervisor = self.state.supervisor
        action = str(body.get("action") or "")
        resolve = getattr(supervisor, "resolve_conflict", None)
        if not callable(resolve):
            self._json(500, {"error": "conflict_resolve_unsupported"})
            return
        if not action:
            raise ApiError(400, "invalid_action", "action is required (keep-user|retake|restore-backup)")
        if action == "restore-backup" and not body.get("confirm"):
            raise ApiError(
                400,
                "confirmation_required",
                "restore-backup overwrites the current proxy settings with the old backup; send confirm=true",
            )
        result = resolve(action, confirm=bool(body.get("confirm")))
        self._json(200, {"resolved": True, **result})

    def _proxy_current(self) -> None:
        """GET /api/proxy/current (contract §3.2): effective + per-service state."""
        manager = getattr(self.state.supervisor, "manager", None)
        if manager is None:
            self._json(404, {"error": "not_found"})
            return
        helper = getattr(manager, "helper", None)
        if helper is None or not helper.exists():
            # A read endpoint must never kick off a swiftc compile (same rule
            # as status()); ask the caller to run takeover/diagnostics first.
            raise ApiError(
                503,
                "helper_not_built",
                "scproxy helper not built yet; run POST /api/takeover or diagnostics first",
            )
        try:
            snapshot = manager.snapshot()
        except SystemProxyError as exc:
            raise ApiError(503, "scproxy_failed", str(exc)[:300])
        self._json(200, snapshot.to_dict())

    def _proxy_backup(self) -> None:
        """GET /api/proxy/backup (contract §3.2): the latest journaled snapshot
        in the ``Snapshot.to_dict`` shape (capturedAt/active/services)."""
        journal = getattr(self.state.supervisor, "journal", None)
        payload = journal.load() if journal is not None else None
        snapshot = (payload or {}).get("snapshot")
        if not isinstance(snapshot, dict):
            raise ApiError(404, "no_backup", "no takeover snapshot in the recovery journal")
        document = dict(snapshot)
        # Additive context on top of the to_dict shape.
        document["journalPhase"] = (payload or {}).get("phase")
        document["journalPath"] = str(journal.path)
        self._json(200, document)


def _record_identity(record: dict[str, Any]) -> AppIdentity:
    """Rebuild the AppIdentity a discovery record was created from (stage 6).

    Used for policy capability checks on the API surface so the evaluator and
    the control layer consult the exact same identity evidence.
    """
    pid = record.get("pid")
    return AppIdentity(
        name=str(record.get("name") or "unknown"),
        executable=str(record.get("executablePath") or ""),
        bundle_id=str(record.get("bundleId") or ""),
        signing_identifier=str(record.get("signingIdentifier") or ""),
        pid=pid if isinstance(pid, int) else None,
        process_start_time=record.get("processStartTime"),
        launch_session_id=str(record.get("launchSessionId") or ""),
        source=str(record.get("source") or "unknown"),
        confidence=str(record.get("confidence") or "unknown"),
        script_path=str(record.get("scriptPath") or ""),
    )


def _port_free(port: int) -> bool:
    import socket

    sock = socket.socket()
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    try:
        sock.bind(("127.0.0.1", port))
        return True
    except OSError:
        return False
    finally:
        sock.close()


def make_handler(state: ApiState) -> type[ControlHandler]:
    return type("BoundControlHandler", (ControlHandler,), {"state": state})


def write_control_token(token_file: Path | None = None) -> tuple[str, Path]:
    """Generate the per-install high-entropy capability token (0600)."""
    path = token_file or control_token_file()
    token = secrets.token_urlsafe(32)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(token, encoding="utf-8")
    os.chmod(path, 0o600)
    return token, path


def _http_get_health(port: int, timeout: float = 2.0) -> tuple[int, Any]:
    import urllib.error
    import urllib.request

    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/api/health", timeout=timeout) as response:
            return response.status, json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as exc:
        try:
            return exc.code, json.loads(exc.read() or b"{}")
        except (json.JSONDecodeError, OSError):
            return exc.code, {}
    except (urllib.error.URLError, OSError, json.JSONDecodeError):
        return 0, {}


# -- daemon lifecycle commands (start/stop/restart/status/doctor) ----------


def _resolve_ports(args: argparse.Namespace) -> tuple[QioqioConfig, dict[str, int]]:
    config, _ = load_qioqio_config()
    ports = config.ports
    resolved = {
        "frontend": args.proxy_port or ports.frontend,
        "mitm": args.mitm_port or ports.mitm,
        "gateway": args.gateway_port or ports.gateway,
        "control": args.control_port or ports.control,
        "socks": getattr(args, "socks_port", None) or ports.socks,
    }
    return config, resolved


def _serve_argv(args: argparse.Namespace, ports: dict[str, int]) -> list[str]:
    config, _ = load_qioqio_config()
    argv = [
        sys.executable,
        "-m",
        "router.control",
        "serve",
        "--proxy-port",
        str(ports["frontend"]),
        "--mitm-port",
        str(ports["mitm"]),
        "--gateway-port",
        str(ports["gateway"]),
        "--control-port",
        str(ports["control"]),
        "--socks-port",
        str(ports.get("socks") or config.ports.socks),
        "--upstream",
        args.upstream or config.ports.upstream,
    ]
    socks_enabled = bool(
        getattr(args, "enable_socks", False) or config.ports.socks_enabled
    )
    if socks_enabled:
        argv.append("--enable-socks")
    if getattr(args, "takeover_socks", False):
        argv.append("--takeover-socks")
    if getattr(args, "takeover", False) is False:
        # Daemon `start` defaults to services-only: applying the system proxy
        # is always an explicit user action (task book §C step 5).
        argv.append("--no-takeover")
    if getattr(args, "no_startup_probe", False):
        argv.append("--no-startup-probe")
    if getattr(args, "stub_services", False):
        argv.append("--stub-services")
    return argv


def cmd_start(args: argparse.Namespace) -> int:
    config, ports = _resolve_ports(args)
    try:
        PortsConfig(
            frontend=ports["frontend"],
            mitm=ports["mitm"],
            gateway=ports["gateway"],
            control=ports["control"],
            socks=ports["socks"],
            socks_enabled=bool(getattr(args, "enable_socks", False) or config.ports.socks_enabled),
            upstream=config.ports.upstream,
        ).validate()
    except ValueError as exc:
        print(json.dumps({"event": "start_failed", "error": f"invalid config: {exc}"}))
        return 2
    lock = InstanceLock()
    holder = lock.holder()
    if holder is not None:
        status, _ = _http_get_health(ports["control"])
        print(
            json.dumps(
                {
                    "event": "already_running",
                    "pid": holder.get("pid"),
                    "controlReachable": status == 200,
                }
            )
        )
        return 0 if status == 200 else 1
    argv = _serve_argv(args, ports)
    log = log_path("control.log")
    log.parent.mkdir(parents=True, exist_ok=True)
    handle = log.open("a", encoding="utf-8")
    process = subprocess.Popen(
        argv,
        cwd=str(ROOT),
        stdout=handle,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    deadline = time.time() + args.timeout
    while time.time() < deadline:
        status, _ = _http_get_health(ports["control"], timeout=1.0)
        if status == 200:
            print(
                json.dumps(
                    {
                        "event": "started",
                        "pid": process.pid,
                        "control": f"http://127.0.0.1:{ports['control']}",
                    }
                )
            )
            handle.close()
            return 0
        if process.poll() is not None:
            break
        time.sleep(0.25)
    tail = log.read_text(encoding="utf-8", errors="replace")[-1500:] if log.exists() else ""
    print(json.dumps({"event": "start_failed", "pid": process.pid, "tail": tail}))
    handle.close()
    return 1


def cmd_stop(args: argparse.Namespace) -> int:
    lock = InstanceLock()
    holder = lock.holder()
    if holder is None:
        print(json.dumps({"event": "not_running"}))
        return 0
    pid = int(holder.get("pid") or 0)
    if not pid or not pid_alive(pid):
        print(json.dumps({"event": "not_running", "staleLock": True, "pid": pid}))
        return 0
    try:
        os.kill(pid, signal.SIGTERM)
    except OSError as exc:
        print(json.dumps({"event": "stop_failed", "error": str(exc)}))
        return 1
    deadline = time.time() + args.timeout
    forced = False
    while time.time() < deadline:
        if not pid_alive(pid):
            break
        time.sleep(0.25)
    else:
        if pid_alive(pid):
            forced = True
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
    print(json.dumps({"event": "stopped", "pid": pid, "forced": forced}))
    return 0


def cmd_restart(args: argparse.Namespace) -> int:
    stop_rc = cmd_stop(args)
    start_rc = cmd_start(args)
    return max(stop_rc, start_rc)


def cmd_status(args: argparse.Namespace) -> int:
    _, ports = _resolve_ports(args)
    lock = InstanceLock()
    holder = lock.holder()
    status, body = _http_get_health(ports["control"], timeout=3.0)
    payload = {
        "running": status == 200,
        "lockHolder": holder,
        "control": {"reachable": status == 200, "body": body if status else None},
    }
    print(json.dumps(payload, ensure_ascii=False, indent=2))
    return 0 if status == 200 else 1


def cmd_doctor(args: argparse.Namespace) -> int:
    config, ports = _resolve_ports(args)
    options = RouterOptions(
        listen_port=ports["frontend"],
        mitm_port=ports["mitm"],
        gateway_port=ports["gateway"],
        control_port=ports["control"],
        upstream=args.upstream or config.ports.upstream,
        takeover=False,
        startup_probe=False,
    )
    supervisor = RouterSupervisor(options)
    report = supervisor.doctor()
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if report.get("ok") else 1


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Agent Router control/supervisor daemon")
    parser.add_argument(
        "command",
        nargs="?",
        default="serve",
        choices=("serve", "start", "stop", "restart", "status", "doctor"),
        help="serve (foreground, default) or manage the daemon",
    )
    parser.add_argument("--listen-host", default="127.0.0.1")
    parser.add_argument("--control-port", type=int, default=None)
    parser.add_argument("--proxy-port", type=int, default=None)
    parser.add_argument("--mitm-port", type=int, default=None)
    parser.add_argument("--gateway-port", type=int, default=None)
    parser.add_argument("--socks-port", type=int, default=None)
    parser.add_argument(
        "--enable-socks",
        action="store_true",
        help="listen on the SOCKS5 frontend port (ports.socks, default 18083)",
    )
    parser.add_argument(
        "--takeover-socks",
        action="store_true",
        help="default for takeover transactions: also point the system SOCKS "
        "setting at the SOCKS5 frontend (POST /api/takeover "
        '{"takeoverSocks": true} is the explicit API path)',
    )
    parser.add_argument("--upstream", default=None)
    parser.add_argument("--service-mode", choices=("active", "all"), default="active")
    parser.add_argument("--tool-mode", choices=("off", "auto", "force"), default="off")
    parser.add_argument("--delay", type=float, default=0.02)
    parser.add_argument("--no-takeover", action="store_true")
    parser.add_argument("--takeover", action="store_true", help="daemon start: apply takeover immediately")
    parser.add_argument("--no-startup-probe", action="store_true")
    parser.add_argument("--stub-services", action="store_true", help="test mode: in-process listeners instead of child processes")
    parser.add_argument("--timeout", type=float, default=30.0)
    return parser.parse_args(argv)


def _serve(args: argparse.Namespace) -> int:
    """Foreground supervisor + control API server (legacy entrypoint)."""
    config, _ = load_qioqio_config()
    ports = {
        "frontend": args.proxy_port or config.ports.frontend,
        "mitm": args.mitm_port or config.ports.mitm,
        "gateway": args.gateway_port or config.ports.gateway,
        "control": args.control_port or config.ports.control,
    }
    options = RouterOptions(
        listen_host=args.listen_host,
        listen_port=ports["frontend"],
        mitm_port=ports["mitm"],
        gateway_port=ports["gateway"],
        control_port=ports["control"],
        socks_port=args.socks_port or config.ports.socks,
        socks_enabled=args.enable_socks or config.ports.socks_enabled,
        takeover_socks=args.takeover_socks,
        upstream=args.upstream or config.ports.upstream,
        service_mode=args.service_mode,
        tool_mode=args.tool_mode,
        delay=args.delay,
        takeover=args.takeover or not args.no_takeover,
        startup_probe=not args.no_startup_probe,
        stub_services=args.stub_services,
    )
    if args.listen_host not in ("127.0.0.1", "localhost"):
        print("refusing to bind control API outside loopback", file=sys.stderr)
        return 2

    lock = InstanceLock()
    try:
        lock.acquire()
    except InstanceBusyError as exc:
        print(json.dumps({"event": "already_running", "holder": exc.info}))
        return 3

    token, _token_file = write_control_token()
    supervisor = RouterSupervisor(options)
    state = ApiState(
        supervisor,
        token=token,
        config=config,
        server_port=options.control_port,
    )
    try:
        server = ThreadingHTTPServer(
            (args.listen_host, options.control_port), make_handler(state)
        )
    except OSError as exc:
        lock.release()
        print(json.dumps({"event": "bind_failed", "error": str(exc)}))
        return 1
    server.daemon_threads = True

    try:
        supervisor.start()
    except Exception as exc:  # noqa: BLE001
        server.server_close()
        lock.release()
        print(json.dumps({"event": "start_failed", "error": str(exc)}), flush=True)
        return 1

    # Stage-7 event pipeline: gateway-log tail + health/journal watchers feed
    # /api/events, /api/requests and /api/diagnostics/events.
    state.start_watchers()

    def shutdown(_signum: int, _frame: Any) -> None:
        state.shutdown_requested.set()
        threading.Thread(target=server.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, shutdown)
    signal.signal(signal.SIGINT, shutdown)
    print(
        json.dumps(
            {
                "event": "ready",
                "control": f"http://{args.listen_host}:{options.control_port}",
                "proxy": f"http://{options.listen_host}:{options.listen_port}",
                "mitm": options.mitm_port,
                "gateway": options.gateway_port,
                "upstream": supervisor.upstream,
                "takeover": options.takeover,
                "tokenFile": str(_token_file),
            },
        ),
        flush=True,
    )
    exit_code = 0
    try:
        server.serve_forever(poll_interval=0.2)
    finally:
        server.server_close()
        state.stop_watchers()
        state.launcher.shutdown_all()
        result = supervisor.stop(restore=True)
        lock.release()
        print(json.dumps({"event": "stopped", **result}), flush=True)
    return exit_code


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.command == "serve":
        return _serve(args)
    if args.command == "start":
        return cmd_start(args)
    if args.command == "stop":
        return cmd_stop(args)
    if args.command == "restart":
        return cmd_restart(args)
    if args.command == "status":
        return cmd_status(args)
    if args.command == "doctor":
        return cmd_doctor(args)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
