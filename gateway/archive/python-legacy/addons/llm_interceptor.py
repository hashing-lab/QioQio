"""mitmproxy addon for process-scoped LLM request capture.

Responsibilities:
  * Defense-in-depth process scope check (the macOS extension already filters).
  * Detect Anthropic Messages / OpenAI Responses / OpenAI Chat endpoints.
  * Strip credentials before the request reaches the local mock gateway.
  * Rewrite the request to the local gateway and let mitmproxy relay the body.
  * Enable streaming for SSE responses.
  * Log metadata only; never log prompts, headers, cookies or tokens.

The addon also attaches the local-capture process metadata (PID and executable
path) to the current asyncio task.  mitmproxy's Python API exposes this on the
underlying mitmproxy_rs.Stream, but not on HTTPFlow, so a small, explicit
monkeypatch is used.  If the patch cannot be installed, capture still works;
the addon then relies on the extension's PID/name filter and the configured
scope options.
"""

from __future__ import annotations

import base64
import contextvars
import fnmatch
import hmac
import ipaddress
import json
import os
import sys
import time
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from mitmproxy import ctx, http

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from capture.llm import (  # noqa: E402
    OPENAI_RESPONSES,
    detect_protocol,
    extract_request_metadata,
)
from gateway.protocols import parse_usage  # noqa: E402
from router.endpoints import EndpointRegistry  # noqa: E402
from router.model_selection import ModelSelectionStrategy  # noqa: E402
from router.policy import (  # noqa: E402
    AppIdentity,
    BypassPolicy,
    OrderedRuleStore,
    PolicyDecision,
    PolicyEvaluator,
    rules_file,
)
from router.providers import ProviderRegistry, providers_file  # noqa: E402

_CURRENT_PROCESS: contextvars.ContextVar[dict[str, Any] | None] = contextvars.ContextVar(
    "agent_router_process", default=None
)
_PATCHED = False

SENSITIVE_HEADERS = frozenset(
    {
        "authorization",
        "proxy-authorization",
        "x-api-key",
        "api-key",
        "cookie",
        "set-cookie",
        "openai-organization",
        "openai-project",
        "chatgpt-account-id",
        "session_id",
        "x-session-id",
        "anthropic-api-key",
    }
)


def _install_process_context_patch() -> bool:
    global _PATCHED
    if _PATCHED:
        return True
    try:
        from mitmproxy.proxy.mode_servers import LocalRedirectorInstance
    except Exception as exc:  # pragma: no cover - platform/version dependent
        ctx.log.warn(f"agent-router: cannot import LocalRedirectorInstance: {exc!r}")
        return False

    original = LocalRedirectorInstance.handle_stream

    async def handle_stream(self, reader, writer=None):  # type: ignore[no-untyped-def]
        info: dict[str, Any] | None = None
        try:
            pid = reader.get_extra_info("pid", None)
            process_name = reader.get_extra_info("process_name", None)
            if pid is not None or process_name:
                info = {"pid": pid, "process_name": process_name}
        except Exception:
            info = None
        token = _CURRENT_PROCESS.set(info)
        try:
            return await original(self, reader, writer)
        finally:
            _CURRENT_PROCESS.reset(token)

    LocalRedirectorInstance.handle_stream = handle_stream  # type: ignore[method-assign]
    _PATCHED = True
    return True


def _path_matches(path: str, pattern: str) -> bool:
    if not path or not pattern:
        return False
    if "*" in pattern or "?" in pattern or "[" in pattern:
        return fnmatch.fnmatchcase(path, pattern)
    return path == pattern


def _is_loopback(host: str) -> bool:
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def _basename(path: str | None) -> str:
    if not path:
        return ""
    return os.path.basename(path.rstrip("/")) or path


def _header_value(value: Any) -> str:
    text = str(value or "")
    return "".join(ch for ch in text if 32 <= ord(ch) < 127)[:300]


class LLMInterceptor:
    def __init__(self) -> None:
        self.gateway_url = "http://127.0.0.1:8787"
        self.gateway_parts: Any = None
        self.capture_mode = "local"
        self.require_scope = True
        self.allow_unscoped = False
        self.target_pids: set[int] = set()
        self.target_paths: tuple[str, ...] = ()
        self.max_body = 32 * 1024 * 1024
        self.log_metadata = True
        self.log_process_path = False
        self.log_file = ""
        self._log_handle = None
        self._log_path: Path | None = None
        self._warned_scope = False
        self.websocket_enabled = True
        self.registry: EndpointRegistry | None = None
        self.policy: BypassPolicy | None = None
        self.registry_file = ""
        self.policy_file = ""
        self.internal_token = ""
        self.require_internal_token = False
        self.model_strategy: ModelSelectionStrategy | None = None
        self.model_config_file = ""
        self.rules_store: OrderedRuleStore | None = None
        self.rules_config_file = ""
        self.providers: ProviderRegistry | None = None
        self.providers_config_file = ""
        self.evaluator: PolicyEvaluator | None = None
        self._client_meta: dict[str, tuple[float, dict[str, Any]]] = {}

    def load(self, loader) -> None:  # type: ignore[no-untyped-def]
        loader.add_option(
            "llm_gateway",
            str,
            "http://127.0.0.1:8787",
            "Local mock gateway base URL (loopback only).",
        )
        loader.add_option(
            "llm_capture_mode",
            str,
            "local",
            "Capture mode: local (system extension) or proxy (explicit HTTPS_PROXY).",
        )
        loader.add_option(
            "llm_require_process_scope",
            bool,
            True,
            "Refuse LLM handling when no local-capture process metadata is available.",
        )
        loader.add_option(
            "llm_allow_unscoped",
            bool,
            False,
            "In local mode, allow handling all flows when no PID/path scope is configured.",
        )
        loader.add_option(
            "llm_target_pids",
            str,
            "",
            "Comma-separated target PIDs (defense-in-depth check).",
        )
        loader.add_option(
            "llm_target_paths",
            str,
            "",
            "Comma-separated exact executable paths or fnmatch patterns (defense-in-depth check).",
        )
        loader.add_option(
            "llm_log_file",
            str,
            "",
            "Optional metadata-only JSONL log path.",
        )
        loader.add_option(
            "llm_log_metadata",
            bool,
            True,
            "Emit one metadata-only info line per handled request to the mitmproxy event log.",
        )
        loader.add_option(
            "llm_log_process_path",
            bool,
            False,
            "Include the full executable path in metadata logs (off by default).",
        )
        loader.add_option(
            "llm_max_body",
            int,
            32 * 1024 * 1024,
            "Maximum request body size to parse and forward.",
        )
        loader.add_option(
            "llm_websocket_enabled",
            bool,
            True,
            "Pass OpenAI Responses WebSocket upgrades to the local gateway.",
        )
        loader.add_option(
            "llm_registry_file",
            str,
            "",
            "Endpoint Registry JSON path (system-proxy mode). Empty keeps legacy detection.",
        )
        loader.add_option(
            "llm_policy_file",
            str,
            "",
            "Bypass Policy JSON path (system-proxy mode).",
        )
        loader.add_option(
            "llm_internal_token_file",
            str,
            "",
            "Token expected from the local proxy frontend on the internal mitm port.",
        )
        loader.add_option(
            "llm_require_internal_token",
            bool,
            False,
            "Reject internal CONNECT requests without the frontend token.",
        )
        loader.add_option(
            "llm_model_config_file",
            str,
            "",
            "Optional model-selection config (default/endpoint/application/manual).",
        )
        loader.add_option(
            "llm_rules_file",
            str,
            "",
            "Ordered canonical rules JSON (empty uses the default runtime path).",
        )
        loader.add_option(
            "llm_providers_file",
            str,
            "",
            "Provider metadata JSON (empty uses the default runtime path).",
        )

        patched = _install_process_context_patch()
        if not patched:
            ctx.log.warn(
                "agent-router: process metadata unavailable; relying on the extension scope only."
            )
        self._reconfigure()
        ctx.log.info(
            f"agent-router: loaded (mode={self.capture_mode}, gateway={self.gateway_url}, "
            f"pids={sorted(self.target_pids)}, paths={list(self.target_paths)})"
        )

    def configure(self, updated) -> None:  # type: ignore[no-untyped-def]
        if not updated:
            return
        if any(key.startswith("llm_") for key in updated):
            self._reconfigure()

    def _reconfigure(self) -> None:
        try:
            self.capture_mode = str(ctx.options.llm_capture_mode or "local").strip().lower()
            self.require_scope = bool(ctx.options.llm_require_process_scope)
            self.allow_unscoped = bool(ctx.options.llm_allow_unscoped)
            self.max_body = max(1024, int(ctx.options.llm_max_body))
            self.log_metadata = bool(ctx.options.llm_log_metadata)
            self.log_process_path = bool(ctx.options.llm_log_process_path)
            self.websocket_enabled = bool(ctx.options.llm_websocket_enabled)
            self.target_pids = {
                int(item.strip())
                for item in str(ctx.options.llm_target_pids or "").split(",")
                if item.strip()
            }
            self.target_paths = tuple(
                item.strip()
                for item in str(ctx.options.llm_target_paths or "").split(",")
                if item.strip()
            )
            self.gateway_url = str(ctx.options.llm_gateway or "").strip().rstrip("/")
        except (AttributeError, TypeError, ValueError) as exc:
            ctx.log.error(f"agent-router: invalid option: {exc!r}")
            return

        parts = urlsplit(self.gateway_url)
        if parts.scheme != "http" or not parts.hostname or not _is_loopback(parts.hostname):
            ctx.log.error(
                "agent-router: llm_gateway must be a loopback http:// URL; "
                "LLM handling is disabled."
            )
            self.gateway_parts = None
        else:
            self.gateway_parts = parts

        log_path = str(ctx.options.llm_log_file or "").strip()
        if log_path != self.log_file:
            if self._log_handle:
                self._log_handle.close()
                self._log_handle = None
            self.log_file = log_path
            if log_path:
                self._log_path = Path(log_path).expanduser()
                self._log_path.parent.mkdir(parents=True, exist_ok=True)
                self._log_handle = self._log_path.open("a", encoding="utf-8")
                ctx.log.info(f"agent-router: metadata log -> {self._log_path}")

        registry_path = str(ctx.options.llm_registry_file or "").strip()
        if registry_path != self.registry_file:
            self.registry_file = registry_path
            try:
                self.registry = EndpointRegistry(registry_path) if registry_path else None
            except Exception as exc:  # noqa: BLE001 - never break the proxy
                self.registry = None
                ctx.log.error(f"agent-router: cannot load endpoint registry: {exc!r}")
        policy_path = str(ctx.options.llm_policy_file or "").strip()
        if policy_path != self.policy_file:
            self.policy_file = policy_path
            try:
                self.policy = BypassPolicy(policy_path) if policy_path else None
            except Exception as exc:  # noqa: BLE001
                self.policy = None
                ctx.log.error(f"agent-router: cannot load bypass policy: {exc!r}")
        self.require_internal_token = bool(ctx.options.llm_require_internal_token)
        model_path = str(ctx.options.llm_model_config_file or "").strip()
        if model_path != self.model_config_file:
            self.model_config_file = model_path
            try:
                self.model_strategy = ModelSelectionStrategy(model_path) if model_path else None
            except Exception as exc:  # noqa: BLE001
                self.model_strategy = None
                ctx.log.error(f"agent-router: cannot load model config: {exc!r}")
        token_path = str(ctx.options.llm_internal_token_file or "").strip()
        self.internal_token = ""
        if token_path:
            try:
                self.internal_token = Path(token_path).read_text(encoding="utf-8").strip()
            except OSError:
                self.internal_token = ""
        rules_path = str(ctx.options.llm_rules_file or "").strip() or str(rules_file())
        if rules_path != self.rules_config_file:
            self.rules_config_file = rules_path
            try:
                self.rules_store = OrderedRuleStore(rules_path)
            except Exception as exc:  # noqa: BLE001 - never break the proxy
                self.rules_store = None
                ctx.log.error(f"agent-router: cannot load ordered rules: {exc!r}")
        providers_path = str(ctx.options.llm_providers_file or "").strip() or str(providers_file())
        if providers_path != self.providers_config_file:
            self.providers_config_file = providers_path
            try:
                from router.providers import production_keystore  # noqa: E402

                self.providers = ProviderRegistry(providers_path, keystore=production_keystore())
            except Exception as exc:  # noqa: BLE001 - never break the proxy
                self.providers = None
                ctx.log.error(f"agent-router: cannot load providers: {exc!r}")
        # The single canonical evaluator (contract §2): pre-TLS and request
        # phase decisions, dry-run and the data plane all share this instance.
        if self.policy is not None:
            self.evaluator = PolicyEvaluator(
                self.policy,
                rules=self.rules_store,
                registry=self.registry,
                providers=self.providers,
            )
        else:
            self.evaluator = None

    def _process_metadata(self) -> dict[str, Any]:
        return _CURRENT_PROCESS.get() or {}

    def _scope_ok(self, info: dict[str, Any]) -> bool:
        pid = info.get("pid")
        path = info.get("process_name") or ""
        has_local_metadata = pid is not None or bool(path)

        if not has_local_metadata:
            if self.capture_mode in ("proxy", "system_proxy"):
                return not self.require_scope or (not self.target_pids and not self.target_paths)
            if not self.require_scope:
                return True
            # A global local capture without any process scope is dangerous:
            # require an explicit opt-in.
            return self.allow_unscoped and not self.target_pids and not self.target_paths

        if self.target_pids and pid not in self.target_pids:
            return False
        if self.target_paths and not any(_path_matches(path, pattern) for pattern in self.target_paths):
            return False
        if self.capture_mode == "local" and not self.target_pids and not self.target_paths:
            return self.allow_unscoped
        return True

    def _write_record(self, record: dict[str, Any]) -> None:
        if self._log_handle:
            try:
                self._log_handle.write(json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n")
                self._log_handle.flush()
            except OSError as exc:
                ctx.log.error(f"agent-router: metadata log write failed: {exc!r}")

    def _metadata_line(self, meta: Any, info: dict[str, Any], host: str, path: str) -> None:
        if not self.log_metadata:
            return
        pid = info.get("pid")
        process = _basename(info.get("process_name"))
        ctx.log.info(
            "agent-router: captured "
            f"{meta.protocol} host={host} path={path.split('?', 1)[0]} "
            f"model={meta.model or 'unknown'!r} stream={meta.stream} "
            f"msgs={meta.message_count} chars={meta.prompt_chars} tools={meta.tool_count} "
            f"pid={pid} process={process or 'unknown'}"
        )

    # -- internal frontend identity / token ------------------------------

    @staticmethod
    def _app_from_payload(payload: dict[str, Any]) -> AppIdentity:
        return AppIdentity(
            name=str(payload.get("name") or "unknown"),
            executable=str(payload.get("executable") or ""),
            bundle_id=str(payload.get("bundle_id") or ""),
            signing_identifier=str(payload.get("signing_identifier") or ""),
            pid=int(payload["pid"]) if str(payload.get("pid") or "").isdigit() else None,
            process_start_time=(
                float(payload["process_start_time"])
                if payload.get("process_start_time") is not None
                else None
            ),
            launch_session_id=str(payload.get("launch_session_id") or ""),
            source=str(payload.get("source") or "unknown"),
            confidence=str(payload.get("confidence") or "unknown"),
        )

    def _app_from_flow(self, flow: http.HTTPFlow) -> AppIdentity:
        data = flow.metadata.get("agent_router_client")
        if not isinstance(data, dict):
            # mitmproxy creates a new HTTPFlow for the decrypted request, but
            # the client connection object is shared with the CONNECT flow.
            identity = getattr(flow.client_conn, "id", "")
            cached = self._client_meta.get(identity)
            if cached and time.time() - cached[0] < 300:
                data = cached[1]
        if isinstance(data, dict):
            return self._app_from_payload(data)
        info = self._process_metadata()
        if info.get("pid") is not None or info.get("process_name"):
            path = str(info.get("process_name") or "")
            return AppIdentity(
                name=_basename(path) or "unknown",
                executable=path,
                pid=info.get("pid"),
                source="network_extension_audit_token",
                confidence="best_effort",
            )
        return AppIdentity()

    def http_connect(self, flow: http.HTTPFlow) -> None:
        """Handle CONNECT received from the local frontend.

        The frontend is the only legitimate caller of the internal mitm port.
        A private token is required in system-proxy mode so a random local
        process cannot use this port as an unauthenticated MITM service.
        """
        token = str(flow.request.headers.get("X-Agent-Router-Token", "") or "")
        # Constant-time comparison, same as the Control API gate (control.py):
        # the port is loopback-only but timing should not leak the token.
        if self.require_internal_token and (
            not self.internal_token or not hmac.compare_digest(token, self.internal_token)
        ):
            flow.response = http.Response.make(
                403,
                b"agent-router: internal mitm port requires the frontend token\n",
                {"Content-Type": "text/plain", "Connection": "close"},
            )
            self._write_record(
                {
                    "ts": time.time(),
                    "event": "internal_connect_rejected",
                    "reason": "invalid_internal_token",
                    "status": 403,
                }
            )
            return
        app_header = str(flow.request.headers.get("X-Agent-Router-App", "") or "")
        payload: dict[str, Any] = {}
        if app_header:
            try:
                padded = app_header + "=" * (-len(app_header) % 4)
                decoded = base64.urlsafe_b64decode(padded.encode("ascii"))
                candidate = json.loads(decoded.decode("utf-8"))
                if isinstance(candidate, dict):
                    payload = candidate
            except (ValueError, UnicodeDecodeError, json.JSONDecodeError):
                payload = {}
        if payload:
            flow.metadata["agent_router_client"] = payload
            identity = getattr(flow.client_conn, "id", "")
            if identity:
                self._client_meta[identity] = (time.time(), payload)
                # Bound the cache; connections are few in the MVP.
                if len(self._client_meta) > 256:
                    cutoff = time.time() - 300
                    self._client_meta = {
                        key: value
                        for key, value in self._client_meta.items()
                        if value[0] >= cutoff
                    }
        for name in list(flow.request.headers.keys()):
            if name.lower().startswith("x-agent-router-"):
                del flow.request.headers[name]

    def _log_decision(
        self,
        flow: http.HTTPFlow,
        app: AppIdentity,
        host: str,
        port: int,
        method: str,
        path: str,
        decision: PolicyDecision,
        websocket: bool,
    ) -> None:
        record = {
            "ts": time.time(),
            "event": "routing_decision",
            "protocol": "websocket" if websocket else "http",
            "host": host,
            "port": port,
            "path": path.split("?", 1)[0],
            "method": method,
            "decision": decision.decision,
            "reason": decision.reason,
            "phase": decision.phase,
            "strategy": decision.strategy,
            "selected_rule_id": decision.selected_rule_id,
            "rule_name": decision.rule_name,
            "provider": decision.provider,
            "fallback": decision.fallback,
            "original_model": decision.original_model,
            "actual_model": decision.actual_model,
            "endpoint_id": decision.endpoint_id,
            "adapter": decision.adapter,
            "application": app.name,
            "application_source": app.source,
            "application_confidence": app.confidence,
            "pid": app.pid,
            "launch_session_id": app.launch_session_id,
            "application_policy": decision.app_policy_legacy,
            "request_modified": decision.request_modified,
            "trace": [entry.to_dict() for entry in decision.trace],
            "capture_mode": self.capture_mode,
            "gateway": self.gateway_url,
        }
        self._write_record(record)
        if self.log_metadata:
            ctx.log.info(
                "agent-router: route "
                f"{decision.decision} strategy={decision.strategy} reason={decision.reason} "
                f"rule={decision.selected_rule_id or '-'} "
                f"host={host} path={path.split('?', 1)[0]} "
                f"app={app.name} pid={app.pid} launch={app.launch_session_id or '-'}"
            )

    def _attach_app_headers(
        self, flow: http.HTTPFlow, app: AppIdentity, decision: PolicyDecision
    ) -> None:
        flow.request.headers["X-Mock-App"] = app.name[:200]
        flow.request.headers["X-Mock-App-Source"] = app.source[:80]
        flow.request.headers["X-Mock-App-Confidence"] = app.confidence[:40]
        flow.request.headers["X-Mock-Launch-Session"] = app.launch_session_id[:200]
        flow.request.headers["X-Mock-Decision"] = decision.reason[:80]
        flow.request.headers["X-Mock-Endpoint-Id"] = decision.endpoint_id[:120]
        flow.request.headers["X-Mock-Strategy"] = decision.strategy[:40]
        flow.request.headers["X-Mock-Rule-Id"] = decision.selected_rule_id[:120]
        if decision.provider:
            flow.request.headers["X-Mock-Provider"] = decision.provider[:120]
        if decision.fallback:
            flow.request.headers["X-Mock-Fallback-Reason"] = str(
                decision.fallback.get("reason", "")
            )[:120]
        if app.pid is not None:
            flow.request.headers["X-Mock-App-Pid"] = str(app.pid)
        if app.executable:
            flow.request.headers["X-Mock-App-Executable"] = _header_value(app.executable)

    def _handle_with_registry(
        self,
        flow: http.HTTPFlow,
        method: str,
        host: str,
        path: str,
    ) -> None:
        """Endpoint-first routing for system-proxy mode.

        Unlike the legacy path, the application is advisory.  A request from
        an unknown process to a known LLM route still goes to the gateway.
        Every decision comes from the single canonical ``PolicyEvaluator``
        (contract §2) over a rule snapshot frozen at request start; the rule
        store is shared with the frontend's pre-TLS view and ``/api/rules``.
        """

        if self.gateway_parts is None or self.registry is None:
            return
        # A plain HTTP proxy request may carry an absolute-form URI; match and
        # rewrite using origin-form so the gateway sees a normal path.
        if "://" in path:
            parts = urlsplit(path)
            path = (parts.path or "/") + (("?" + parts.query) if parts.query else "")
        port = flow.request.port
        websocket = (
            method == "GET"
            and flow.request.headers.get("upgrade", "").lower() == "websocket"
        )
        app = self._app_from_flow(flow)

        # Freeze the ordered rules at request start: config updates only
        # affect new requests (contract §1.6, ARCH §6).
        frozen = self.evaluator.freeze() if self.evaluator is not None else None

        unsupported = ""
        if websocket and flow.request.headers.get("Sec-WebSocket-Protocol"):
            # We do not know the semantics of an arbitrary subprotocol; the
            # evaluator turns this into a safe passthrough with trace.
            unsupported = "unsupported_websocket_subprotocol"

        match = self.registry.match(host, port, method, path, websocket=websocket)

        meta = None
        payload: Any = None
        if match is not None and not websocket and not unsupported:
            content = flow.request.content or b""
            if len(content) > self.max_body:
                unsupported = "body_too_large"
            else:
                try:
                    payload = json.loads(content.decode("utf-8")) if content else {}
                except (UnicodeDecodeError, json.JSONDecodeError):
                    unsupported = "non_json_body"
                else:
                    if not isinstance(payload, dict):
                        unsupported = "non_object_json"
            if not unsupported and isinstance(payload, dict):
                meta = extract_request_metadata(match.protocol, payload)
        original_model = meta.model if meta is not None else ""

        decision = self._canonical_decision(
            app,
            host,
            port,
            method,
            path,
            websocket=websocket,
            match=match,
            original_model=original_model,
            unsupported=unsupported,
            frozen=frozen,
        )
        self._log_decision(flow, app, host, port, method, path, decision, websocket)
        if not decision.to_gateway:
            flow.metadata["agent_router_passthrough"] = {
                "reason": decision.reason,
                "host": host,
                "path": path.split("?", 1)[0],
                "started": time.time(),
                "application": app.name,
                "request_modified": False,
                "protocol": match.protocol if match is not None else "",
            }
            return
        assert match is not None
        protocol = match.protocol
        requested_model = decision.actual_model
        selection_dict: dict[str, Any] | None = None
        if decision.strategy == "route" and not requested_model and self.model_strategy is not None:
            # Legacy model-selection config remains an input provider: a route
            # decision without an explicit rule model resolves through it
            # (manual > session > application > endpoint > default).
            session_key = app.launch_session_id or str(getattr(flow.client_conn, "id", ""))
            selection = self.model_strategy.choose(
                endpoint_id=match.endpoint_id,
                application_key=app.stable_key,
                session_id=session_key,
            )
            requested_model = selection.model
            selection_dict = selection.to_dict()
        info = {
            "pid": app.pid,
            "process_name": app.executable,
        }
        started = time.time()
        original_host = host
        original_path = path

        if websocket:
            record = {
                "ts": started,
                "event": "websocket_upgrade",
                "protocol": protocol,
                "host": host,
                "path": path.split("?", 1)[0],
                "method": method,
                "pid": app.pid,
                "process": app.name,
                "transport": "wss" if flow.request.scheme == "https" else "ws",
                "application": app.name,
                "application_source": app.source,
                "application_confidence": app.confidence,
                "launch_session_id": app.launch_session_id,
                "endpoint_id": match.endpoint_id,
                "decision": decision.reason,
                "strategy": decision.strategy,
                "selected_rule_id": decision.selected_rule_id,
                "provider": decision.provider,
                "original_model": original_model,
                "request_modified": decision.request_modified,
                "capture_mode": self.capture_mode,
                "gateway": self.gateway_url,
            }
            self._write_record(record)
            self._rewrite_to_gateway(
                flow,
                protocol,
                info,
                started,
                websocket=True,
                original_host=original_host,
                original_path=original_path,
                original_model=original_model,
                stream=True,
                route_mode=decision.strategy,
            )
            self._attach_app_headers(flow, app, decision)
            if decision.strategy == "route" and requested_model:
                flow.request.headers["X-Mock-Requested-Model"] = requested_model
                if selection_dict is not None:
                    flow.metadata["agent_router_model_selection"] = selection_dict
            return

        if meta is None:
            # A gateway decision without a parsed body must not forward an
            # unparsed rewrite: fail safe to passthrough instead.
            self._mark_unsupported_passthrough(flow, app, host, path, "unparsed_body", 0)
            return
        record = {
            "ts": started,
            "event": "capture",
            "protocol": protocol,
            "host": original_host,
            "path": original_path.split("?", 1)[0],
            "method": method,
            "pid": app.pid,
            "process": app.name,
            "original_model": meta.model,
            "actual_model": requested_model or meta.model,
            "stream": meta.stream,
            "message_count": meta.message_count,
            "prompt_chars": meta.prompt_chars,
            "system_chars": meta.system_chars,
            "tool_count": meta.tool_count,
            "tool_names": list(meta.tool_names),
            "has_code": meta.has_code,
            "application": app.name,
            "application_source": app.source,
            "application_confidence": app.confidence,
            "launch_session_id": app.launch_session_id,
            "endpoint_id": match.endpoint_id,
            "decision": decision.reason,
            "strategy": decision.strategy,
            "selected_rule_id": decision.selected_rule_id,
            "provider": decision.provider,
            "fallback": decision.fallback,
            "request_modified": decision.request_modified,
            "capture_mode": self.capture_mode,
            "gateway": self.gateway_url,
        }
        self._write_record(record)
        self._metadata_line(meta, info, original_host, original_path)
        self._rewrite_to_gateway(
            flow,
            protocol,
            info,
            started,
            websocket=False,
            original_host=original_host,
            original_path=original_path,
            original_model=meta.model,
            stream=meta.stream,
            route_mode=decision.strategy,
        )
        self._attach_app_headers(flow, app, decision)
        if decision.strategy == "route" and requested_model:
            flow.request.headers["X-Mock-Requested-Model"] = requested_model
            if selection_dict is not None:
                flow.metadata["agent_router_model_selection"] = selection_dict

    def _canonical_decision(
        self,
        app: AppIdentity,
        host: str,
        port: int,
        method: str,
        path: str,
        *,
        websocket: bool,
        match: Any | None,
        original_model: str,
        unsupported: str,
        frozen: Any | None,
    ) -> PolicyDecision:
        """Single decision source for the request phase (contract §2)."""

        if self.evaluator is None:
            # No bypass policy file configured: keep the historical minimal
            # behaviour (known supported endpoint -> gateway; else passthrough).
            if unsupported:
                return PolicyDecision(
                    decision="passthrough",
                    strategy="inherit",
                    reason=unsupported,
                    phase="request",
                    endpoint_id=match.endpoint_id if match else "",
                    adapter=match.adapter if match else "",
                )
            if match is None:
                return PolicyDecision(
                    decision="passthrough",
                    strategy="inherit",
                    reason="unknown_endpoint",
                    phase="request",
                )
            if not match.supported_by_gateway:
                return PolicyDecision(
                    decision="passthrough",
                    strategy="inherit",
                    reason="unsupported_adapter",
                    phase="request",
                    endpoint_id=match.endpoint_id,
                    adapter=match.adapter,
                    original_model=original_model,
                    detail=match.adapter,
                )
            return PolicyDecision(
                decision="route",
                strategy="route",
                reason="known_endpoint",
                phase="request",
                endpoint_id=match.endpoint_id,
                adapter=match.adapter,
                original_model=original_model,
                request_modified=True,
            )
        return self.evaluator.evaluate(
            app=app,
            host=host,
            port=port,
            phase="request",
            match=match,
            method=method,
            path=path,
            websocket=websocket,
            original_model=original_model,
            unsupported=unsupported,
            frozen=frozen,
        )

    def _mark_unsupported_passthrough(
        self,
        flow: http.HTTPFlow,
        app: AppIdentity,
        host: str,
        path: str,
        reason: str,
        size: int,
    ) -> None:
        flow.metadata["agent_router_passthrough"] = {
            "reason": reason,
            "host": host,
            "path": path.split("?", 1)[0],
            "started": time.time(),
            "application": app.name,
            "request_modified": False,
        }
        self._write_record(
            {
                "ts": time.time(),
                "event": "passthrough",
                "decision": "passthrough",
                "reason": reason,
                "host": host,
                "path": path.split("?", 1)[0],
                "method": flow.request.method,
                "application": app.name,
                "application_source": app.source,
                "application_confidence": app.confidence,
                "pid": app.pid,
                "launch_session_id": app.launch_session_id,
                "request_modified": False,
                "body_bytes": size,
                "capture_mode": self.capture_mode,
                "gateway": self.gateway_url,
            }
        )

    def request(self, flow: http.HTTPFlow) -> None:
        method = flow.request.method.upper()
        if method == "CONNECT":
            # Let the client's explicit proxy CONNECT proceed; the decrypted
            # inner request is a separate HTTPFlow and will be handled below.
            return

        host = flow.request.pretty_host
        path = flow.request.path

        if self.registry is not None:
            self._handle_with_registry(flow, method, host, path)
            return

        # Codex 0.171.0 uses a native Responses WebSocket transport.  Forward
        # the upgrade to the local gateway instead of refusing it: returning
        # 426 forces an HTTP fallback and defeats the point of this MVP.
        is_ws_upgrade = (
            method == "GET"
            and flow.request.headers.get("upgrade", "").lower() == "websocket"
            and detect_protocol(host, path, "POST") == OPENAI_RESPONSES
        )
        if is_ws_upgrade:
            if not self.websocket_enabled or self.gateway_parts is None:
                return
            info = self._process_metadata()
            if not self._scope_ok(info):
                if not self._warned_scope:
                    ctx.log.warn(
                        "agent-router: a Responses WebSocket upgrade was outside the configured "
                        "process scope and was passed through untouched."
                    )
                    self._warned_scope = True
                return
            started = time.time()
            process_path = info.get("process_name") or ""
            record = {
                "ts": started,
                "event": "websocket_upgrade",
                "protocol": OPENAI_RESPONSES,
                "host": host,
                "path": path.split("?", 1)[0],
                "method": method,
                "pid": info.get("pid"),
                "process": _basename(process_path),
                "process_path": process_path if self.log_process_path else "",
                "transport": "wss" if flow.request.scheme == "https" else "ws",
                "capture_mode": self.capture_mode,
                "gateway": self.gateway_url,
            }
            self._write_record(record)
            if self.log_metadata:
                ctx.log.info(
                    "agent-router: forwarding Responses WebSocket upgrade "
                    f"host={host} path={path.split('?', 1)[0]} "
                    f"pid={info.get('pid')} process={_basename(process_path) or 'unknown'}"
                )
            self._rewrite_to_gateway(
                flow,
                OPENAI_RESPONSES,
                info,
                started,
                websocket=True,
                original_host=host,
                original_path=path,
                original_model="",
                stream=True,
            )
            return

        protocol = detect_protocol(host, path, method)
        if protocol is None:
            return
        if self.gateway_parts is None:
            return

        info = self._process_metadata()
        if not self._scope_ok(info):
            if not self._warned_scope:
                ctx.log.warn(
                    "agent-router: an LLM flow was not handled because it is outside the "
                    "configured process scope (or local process metadata is missing). "
                    "Use --pid with a local capture instance, or --mode proxy."
                )
                self._warned_scope = True
            return

        content = flow.request.content or b""
        if len(content) > self.max_body:
            ctx.log.warn(f"agent-router: body too large to parse ({len(content)} bytes); passing through.")
            return
        try:
            payload = json.loads(content.decode("utf-8")) if content else {}
        except (UnicodeDecodeError, json.JSONDecodeError):
            ctx.log.warn("agent-router: LLM request body is not JSON; passing through.")
            return
        if not isinstance(payload, dict):
            return

        meta = extract_request_metadata(protocol, payload)
        started = time.time()
        original_host = flow.request.pretty_host
        original_path = flow.request.path
        pid = info.get("pid")
        process_path = info.get("process_name") or ""
        record = {
            "ts": started,
            "event": "capture",
            "protocol": protocol,
            "host": original_host,
            "path": original_path.split("?", 1)[0],
            "method": flow.request.method,
            "pid": pid,
            "process": _basename(process_path),
            "process_path": process_path if self.log_process_path else "",
            "original_model": meta.model,
            "stream": meta.stream,
            "message_count": meta.message_count,
            "prompt_chars": meta.prompt_chars,
            "system_chars": meta.system_chars,
            "tool_count": meta.tool_count,
            "tool_names": list(meta.tool_names),
            "has_code": meta.has_code,
            "capture_mode": self.capture_mode,
            "gateway": self.gateway_url,
        }
        self._write_record(record)
        self._metadata_line(meta, info, original_host, original_path)

        self._rewrite_to_gateway(
            flow,
            protocol,
            info,
            started,
            websocket=False,
            original_host=original_host,
            original_path=original_path,
            original_model=meta.model,
            stream=meta.stream,
        )

    def _rewrite_to_gateway(
        self,
        flow: http.HTTPFlow,
        protocol: str,
        info: dict[str, Any],
        started: float,
        *,
        websocket: bool,
        original_host: str,
        original_path: str,
        original_model: str,
        stream: bool,
        route_mode: str = "route",
    ) -> None:
        """Rewrite the request to the loopback gateway without touching TLS.

        WebSocket upgrades keep ``Upgrade``, ``Connection``,
        ``Sec-WebSocket-Key``, ``Sec-WebSocket-Version``,
        ``Sec-WebSocket-Protocol`` and ``Sec-WebSocket-Extensions`` exactly as
        the client sent them.  Only credentials are removed.  ``route_mode``
        tells the gateway whether to rewrite the model (``route``) or answer
        with the original model (``keep``).
        """

        pid = info.get("pid")
        process_path = info.get("process_name") or ""
        for name in list(flow.request.headers.keys()):
            if name.lower() in SENSITIVE_HEADERS:
                del flow.request.headers[name]

        parts = self.gateway_parts
        assert parts is not None and parts.hostname is not None
        gateway_port = parts.port or 80
        flow.request.scheme = "http"
        flow.request.host = parts.hostname
        flow.request.port = gateway_port
        flow.request.path = original_path
        flow.request.headers["Host"] = f"{parts.hostname}:{gateway_port}"
        flow.request.headers["X-Mock-Protocol"] = protocol
        flow.request.headers["X-Mock-Original-Host"] = original_host
        flow.request.headers["X-Mock-Original-Path"] = original_path.split("?", 1)[0]
        flow.request.headers["X-Mock-Pid"] = str(pid or "")
        flow.request.headers["X-Mock-Process"] = _basename(process_path)
        flow.request.headers["X-Mock-Capture-Mode"] = self.capture_mode
        flow.request.headers["X-Mock-Route-Mode"] = (route_mode or "route")[:40]
        if websocket:
            flow.request.headers["X-Mock-WebSocket"] = "1"
        if stream or websocket:
            flow.request.headers["X-Mock-Stream"] = "1"
        try:
            flow.server_conn.via = None
        except (AttributeError, RuntimeError):
            pass

        flow.metadata["agent_router"] = {
            "handled": True,
            "protocol": protocol,
            "host": original_host,
            "path": original_path.split("?", 1)[0],
            "original_model": original_model,
            "pid": pid,
            "process": _basename(process_path),
            "started": started,
            "stream": stream,
            "websocket": websocket,
            "request_id": "",
        }

    def responseheaders(self, flow: http.HTTPFlow) -> None:
        meta = flow.metadata.get("agent_router")
        if not meta or not meta.get("handled") or flow.response is None:
            return
        if meta.get("websocket") or flow.response.status_code == 101:
            return
        content_type = flow.response.headers.get("content-type", "").lower()
        if "text/event-stream" in content_type:
            flow.response.stream = True
            ctx.log.debug("agent-router: streaming SSE response from mock gateway")

    def _upstream_usage(self, flow: http.HTTPFlow) -> dict[str, Any]:
        """Parse genuine upstream usage from a buffered passthrough response.

        Only non-stream JSON bodies are parsed; SSE bodies are never buffered
        so their usage stays absent rather than being invented.  Values parsed
        here are upstream-reported (quality=upstream).
        """

        response = flow.response
        if response is None or response.stream:
            return {}
        content_type = response.headers.get("content-type", "").lower()
        if "json" not in content_type:
            return {}
        passthrough = flow.metadata.get("agent_router_passthrough") or {}
        host = str(passthrough.get("host") or flow.request.pretty_host)
        path = str(passthrough.get("path") or flow.request.path)
        protocol = str(passthrough.get("protocol") or "") or detect_protocol(host, path, flow.request.method)
        if not protocol:
            return {}
        try:
            text = response.get_text(strict=False)
            payload = json.loads(text) if text else None
        except (UnicodeDecodeError, ValueError, json.JSONDecodeError):
            return {}
        usage = parse_usage(protocol, payload)
        if usage is None:
            return {}
        return {
            **usage,
            "usage_quality": "upstream",
            "usage_method": "upstream_response",
        }

    def _gateway_usage(self, flow: http.HTTPFlow, protocol: str) -> dict[str, Any]:
        """Parse usage from a buffered local-gateway response.

        The gateway generates its own usage estimates (chars/4); they are
        labelled estimated, never upstream (ARCH §10).
        """

        response = flow.response
        if response is None or response.stream:
            return {}
        content_type = response.headers.get("content-type", "").lower()
        if "json" not in content_type:
            return {}
        try:
            text = response.get_text(strict=False)
            payload = json.loads(text) if text else None
        except (UnicodeDecodeError, ValueError, json.JSONDecodeError):
            return {}
        usage = parse_usage(protocol, payload)
        if usage is None:
            return {}
        return {
            **usage,
            "usage_quality": "estimated",
            "usage_method": "gateway_estimate",
        }

    def response(self, flow: http.HTTPFlow) -> None:
        passthrough = flow.metadata.get("agent_router_passthrough")
        if passthrough and flow.response is not None:
            record = {
                "ts": time.time(),
                "event": "passthrough_response",
                "status": flow.response.status_code,
                "reason": passthrough.get("reason", ""),
                "host": passthrough.get("host", ""),
                "path": passthrough.get("path", ""),
                "application": passthrough.get("application", ""),
                "request_modified": False,
                "duration_ms": round(
                    (time.time() - float(passthrough.get("started") or time.time())) * 1000,
                    3,
                ),
                "capture_mode": self.capture_mode,
                "gateway": self.gateway_url,
            }
            record.update(self._upstream_usage(flow))
            self._write_record(record)
            return
        meta = flow.metadata.get("agent_router")
        if not meta or not meta.get("handled") or flow.response is None:
            return
        duration_ms = round((time.time() - float(meta.get("started") or time.time())) * 1000, 3)
        if meta.get("websocket") or flow.response.status_code == 101:
            self._write_record(
                {
                    "ts": time.time(),
                    "event": "websocket_handshake",
                    "protocol": meta.get("protocol", ""),
                    "host": meta.get("host", ""),
                    "path": meta.get("path", ""),
                    "pid": meta.get("pid"),
                    "process": meta.get("process", ""),
                    "transport": "wss",
                    "status": flow.response.status_code,
                    "duration_ms": duration_ms,
                    "capture_mode": self.capture_mode,
                    "gateway": self.gateway_url,
                }
            )
            if self.log_metadata:
                ctx.log.info(
                    f"agent-router: WebSocket handshake status={flow.response.status_code} "
                    f"pid={meta.get('pid')} process={meta.get('process') or 'unknown'}"
                )
            return
        record = {
            "ts": time.time(),
            "event": "response",
            "protocol": meta.get("protocol", ""),
            "host": meta.get("host", ""),
            "path": meta.get("path", ""),
            "pid": meta.get("pid"),
            "process": meta.get("process", ""),
            "request_id": flow.response.headers.get("X-Mock-Request-Id", ""),
            "original_model": meta.get("original_model", ""),
            "routed_model": flow.response.headers.get("x-mock-route", ""),
            "score": flow.response.headers.get("x-mock-score", ""),
            "stream": bool(meta.get("stream")),
            "status": flow.response.status_code,
            "duration_ms": duration_ms,
            "bytes_sent": None if meta.get("stream") else len(flow.response.content or b""),
            "capture_mode": self.capture_mode,
            "gateway": self.gateway_url,
        }
        if not meta.get("stream"):
            record.update(self._gateway_usage(flow, str(meta.get("protocol") or "")))
        self._write_record(record)
        if self.log_metadata:
            ctx.log.info(
                f"agent-router: returned {flow.response.status_code} "
                f"route={record['routed_model'] or 'unknown'} "
                f"model={record['original_model'] or 'unknown'!r} "
                f"pid={record['pid']} {duration_ms}ms"
            )

    # -- WebSocket lifecycle (mitmproxy hooks) ---------------------------

    def websocket_start(self, flow: http.HTTPFlow) -> None:
        meta = flow.metadata.get("agent_router")
        if not meta or not meta.get("websocket"):
            return
        if self.log_metadata:
            ctx.log.info(
                "agent-router: WebSocket connected "
                f"host={meta.get('host')} path={meta.get('path')} pid={meta.get('pid')}"
            )

    def websocket_message(self, flow: http.HTTPFlow) -> None:
        meta = flow.metadata.get("agent_router")
        if not meta or not meta.get("websocket") or not flow.websocket:
            return
        if not flow.websocket.messages:
            return
        message = flow.websocket.messages[-1]
        if not message.is_text:
            return
        try:
            payload = json.loads(message.content.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            return
        if not isinstance(payload, dict):
            return
        message_type = str(payload.get("type") or "")
        if message.from_client:
            if message_type != "response.create":
                return
            request_meta = extract_request_metadata(OPENAI_RESPONSES, payload)
            self._write_record(
                {
                    "ts": time.time(),
                    "event": "websocket_request",
                    "protocol": OPENAI_RESPONSES,
                    "host": meta.get("host", ""),
                    "path": meta.get("path", ""),
                    "pid": meta.get("pid"),
                    "process": meta.get("process", ""),
                    "message_type": message_type,
                    "original_model": request_meta.model,
                    "stream": True,
                    "message_count": request_meta.message_count,
                    "prompt_chars": request_meta.prompt_chars,
                    "tool_count": request_meta.tool_count,
                    "tool_names": list(request_meta.tool_names),
                    "generate": payload.get("generate", True) is not False,
                    "previous_response_id": str(payload.get("previous_response_id") or ""),
                    "capture_mode": self.capture_mode,
                    "gateway": self.gateway_url,
                }
            )
            if self.log_metadata:
                ctx.log.info(
                    "agent-router: ws response.create "
                    f"model={request_meta.model or 'unknown'!r} "
                    f"msgs={request_meta.message_count} chars={request_meta.prompt_chars} "
                    f"tools={request_meta.tool_count} pid={meta.get('pid')}"
                )
            return

        if message_type not in (
            "response.completed",
            "response.incomplete",
            "response.failed",
            "error",
            "response.interrupt.accepted",
            "response.interrupt.failed",
        ):
            return
        response_id = ""
        response = payload.get("response")
        if isinstance(response, dict):
            response_id = str(response.get("id") or "")
        self._write_record(
            {
                "ts": time.time(),
                "event": "websocket_response",
                "protocol": OPENAI_RESPONSES,
                "host": meta.get("host", ""),
                "path": meta.get("path", ""),
                "pid": meta.get("pid"),
                "process": meta.get("process", ""),
                "message_type": message_type,
                "event_type": message_type,
                "response_id": response_id or str(payload.get("response_id") or ""),
                "stream": True,
                "capture_mode": self.capture_mode,
                "gateway": self.gateway_url,
            }
        )
        if self.log_metadata:
            ctx.log.info(
                f"agent-router: ws event {message_type} "
                f"response_id={response_id or '-'} pid={meta.get('pid')}"
            )

    def websocket_end(self, flow: http.HTTPFlow) -> None:
        meta = flow.metadata.get("agent_router")
        if not meta or not meta.get("websocket"):
            return
        close_code = flow.websocket.close_code if flow.websocket else None
        duration_ms = round((time.time() - float(meta.get("started") or time.time())) * 1000, 3)
        self._write_record(
            {
                "ts": time.time(),
                "event": "websocket_end",
                "protocol": OPENAI_RESPONSES,
                "host": meta.get("host", ""),
                "path": meta.get("path", ""),
                "pid": meta.get("pid"),
                "process": meta.get("process", ""),
                "close_code": close_code,
                "duration_ms": duration_ms,
                "capture_mode": self.capture_mode,
                "gateway": self.gateway_url,
            }
        )
        if self.log_metadata:
            ctx.log.info(
                f"agent-router: WebSocket closed code={close_code} pid={meta.get('pid')}"
            )

    def error(self, flow: http.HTTPFlow) -> None:
        passthrough = flow.metadata.get("agent_router_passthrough")
        if passthrough:
            self._write_record(
                {
                    "ts": time.time(),
                    "event": "passthrough_error",
                    "reason": passthrough.get("reason", ""),
                    "host": passthrough.get("host", ""),
                    "path": passthrough.get("path", ""),
                    "application": passthrough.get("application", ""),
                    "request_modified": False,
                    "error": str(flow.error)[:300] if flow.error else "unknown",
                    "capture_mode": self.capture_mode,
                    "gateway": self.gateway_url,
                }
            )
            return
        meta = flow.metadata.get("agent_router")
        if not meta or not meta.get("handled"):
            return
        record = {
            "ts": time.time(),
            "event": "error",
            "protocol": meta.get("protocol", ""),
            "host": meta.get("host", ""),
            "path": meta.get("path", ""),
            "pid": meta.get("pid"),
            "process": meta.get("process", ""),
            "original_model": meta.get("original_model", ""),
            "error": str(flow.error)[:300] if flow.error else "unknown",
            "capture_mode": self.capture_mode,
            "gateway": self.gateway_url,
        }
        self._write_record(record)

    def done(self) -> None:
        if self._log_handle:
            self._log_handle.close()
            self._log_handle = None


addons = [LLMInterceptor()]
