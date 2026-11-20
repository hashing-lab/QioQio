"""Bypass and routing policy with explicit precedence.

Precedence (highest first):
  1. global bypass host
  2. application bypass_all
  3. endpoint bypass (host, optionally path)
  4. application bypass_llm on a known LLM endpoint
  5. known LLM endpoint -> gateway
  6. unknown endpoint -> passthrough

Application identity is advisory: an unknown application still reaches the
gateway for a known endpoint.  Only a positively identified application with a
bypass policy can bypass.
"""

from __future__ import annotations

import fnmatch
import json
import threading
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from router.config import policy_file, policy_overrides_file, read_json
from router.endpoints import EndpointMatch

POLICIES = ("inherit", "bypass_llm", "bypass_all")


@dataclass(frozen=True)
class AppIdentity:
    name: str = "unknown"
    executable: str = ""
    bundle_id: str = ""
    signing_identifier: str = ""
    pid: int | None = None
    process_start_time: float | None = None
    launch_session_id: str = ""
    source: str = "unknown"  # console_launch | network_extension_audit_token | socket_attribution | unknown
    confidence: str = "unknown"  # authoritative | best_effort | unknown

    @property
    def stable_key(self) -> str:
        # A console-launched agent is identified by its launch declaration even
        # when the executable is a generic interpreter (python3, node).
        if self.source == "console_launch" and self.launch_session_id:
            return f"launch:{self.executable}:{self.name}"
        if self.signing_identifier:
            return "signing:" + self.signing_identifier
        if self.bundle_id:
            return "bundle:" + self.bundle_id
        if self.executable:
            return "exec:" + self.executable
        if self.launch_session_id:
            return "launch:" + self.launch_session_id
        if self.pid is not None:
            return f"pid:{self.pid}:{self.process_start_time or 0}"
        return "unknown"

    def to_dict(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "executablePath": self.executable,
            "bundleId": self.bundle_id or None,
            "signingIdentifier": self.signing_identifier or None,
            "pid": self.pid,
            "processStartTime": self.process_start_time,
            "launchSessionId": self.launch_session_id or None,
            "source": self.source,
            "confidence": self.confidence,
        }


@dataclass(frozen=True)
class ApplicationRule:
    policy: str
    signing_identifier: str = ""
    bundle_id: str = ""
    executable: str = ""

    def matches(self, app: AppIdentity) -> bool:
        if self.signing_identifier:
            return bool(app.signing_identifier) and app.signing_identifier == self.signing_identifier
        if self.bundle_id:
            return bool(app.bundle_id) and app.bundle_id == self.bundle_id
        if self.executable:
            if not app.executable:
                return False
            if any(ch in self.executable for ch in "*?["):
                return fnmatch.fnmatchcase(app.executable, self.executable)
            return app.executable == self.executable
        return False


@dataclass(frozen=True)
class EndpointBypass:
    host: str
    paths: tuple[str, ...] = ()

    def host_matches(self, host: str) -> bool:
        return fnmatch.fnmatchcase(host.lower().rstrip("."), self.host.lower())

    def path_matches(self, path: str) -> bool:
        if not self.paths:
            return True
        clean = path.split("?", 1)[0] or "/"
        return any(fnmatch.fnmatchcase(clean, pattern) for pattern in self.paths)


@dataclass(frozen=True)
class Decision:
    action: str  # gateway | passthrough
    reason: str
    phase: str  # pre_tls | request
    endpoint_id: str = ""
    app_policy: str = "inherit"
    request_modified: bool = False
    detail: str = ""

    @property
    def to_gateway(self) -> bool:
        return self.action == "gateway"

    def to_dict(self) -> dict[str, Any]:
        return {
            "decision": self.action,
            "reason": self.reason,
            "phase": self.phase,
            "endpoint_id": self.endpoint_id,
            "application_policy": self.app_policy,
            "request_modified": self.request_modified,
            "detail": self.detail,
        }


def _parse_app_rule(raw: dict[str, Any]) -> ApplicationRule:
    policy = str(raw.get("policy") or "inherit")
    if policy not in POLICIES:
        policy = "inherit"
    return ApplicationRule(
        policy=policy,
        signing_identifier=str(raw.get("signing_identifier") or ""),
        bundle_id=str(raw.get("bundle_id") or ""),
        executable=str(raw.get("executable") or ""),
    )


class BypassPolicy:
    def __init__(
        self,
        path: str | Path | None = None,
        overrides_path: str | Path | None = None,
        data: dict[str, Any] | None = None,
    ):
        self.path = Path(path) if path else policy_file()
        self.overrides_path = Path(overrides_path) if overrides_path else policy_overrides_file()
        self._lock = threading.RLock()
        self._mtime_ns: int | None = None
        self._overrides_mtime_ns: int | None = None
        self._global_bypass: tuple[str, ...] = ()
        self._bypass_endpoints: tuple[EndpointBypass, ...] = ()
        self._applications: tuple[ApplicationRule, ...] = ()
        self._overrides: dict[str, str] = {}
        self._static = data is not None
        if data is not None:
            self._apply(data)
        else:
            self.reload(force=True)
        # Overrides are always loaded; they are the console-editable layer.
        self.reload_overrides(force=True)

    def _apply(self, data: dict[str, Any]) -> None:
        if not isinstance(data, dict):
            data = {}
        with self._lock:
            self._global_bypass = tuple(
                str(item).lower().rstrip(".")
                for item in data.get("global_bypass_hosts") or []
                if item
            )
            self._bypass_endpoints = tuple(
                EndpointBypass(
                    host=str(item.get("host") or "").lower().rstrip("."),
                    paths=tuple(str(path) for path in item.get("paths") or []),
                )
                for item in data.get("bypass_endpoints") or []
                if isinstance(item, dict) and item.get("host")
            )
            self._applications = tuple(
                _parse_app_rule(item)
                for item in data.get("applications") or []
                if isinstance(item, dict)
            )

    def reload(self, force: bool = False) -> bool:
        try:
            mtime = self.path.stat().st_mtime_ns
        except OSError:
            if force:
                self._apply({})
                self._mtime_ns = None
            return False
        if not force and self._mtime_ns == mtime:
            return False
        try:
            data = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            if force:
                self._apply({})
            return False
        self._apply(data)
        self._mtime_ns = mtime
        return True

    def reload_overrides(self, force: bool = False) -> bool:
        try:
            mtime = self.overrides_path.stat().st_mtime_ns
        except OSError:
            if force:
                with self._lock:
                    self._overrides = {}
                    self._overrides_mtime_ns = None
            return False
        if not force and self._overrides_mtime_ns == mtime:
            return False
        data = read_json(self.overrides_path, {}) or {}
        with self._lock:
            self._overrides = {
                str(key): str(value)
                for key, value in data.items()
                if str(value) in POLICIES
            }
            self._overrides_mtime_ns = mtime
        return True

    def reload_if_changed(self) -> None:
        if not self._static:
            self.reload()
        self.reload_overrides()

    # -- matching --------------------------------------------------------

    def global_bypass(self, host: str) -> bool:
        normalized = host.lower().rstrip(".")
        return any(fnmatch.fnmatchcase(normalized, pattern) for pattern in self._global_bypass)

    def endpoint_bypass_host(self, host: str) -> EndpointBypass | None:
        for rule in self._bypass_endpoints:
            if rule.host_matches(host):
                return rule
        return None

    def endpoint_bypass_request(self, host: str, path: str) -> EndpointBypass | None:
        for rule in self._bypass_endpoints:
            if rule.host_matches(host) and rule.path_matches(path):
                return rule
        return None

    def application_policy(self, app: AppIdentity) -> str:
        self.reload_if_changed()
        with self._lock:
            override = self._overrides.get(app.stable_key)
            if override in POLICIES:
                return override
            for rule in self._applications:
                if rule.matches(app):
                    return rule.policy
        return "inherit"

    def set_application_policy(self, stable_key: str, policy: str) -> None:
        if policy not in POLICIES:
            raise ValueError(f"policy must be one of {POLICIES}")
        with self._lock:
            data = read_json(self.overrides_path, {}) or {}
            if not isinstance(data, dict):
                data = {}
            data[stable_key] = policy
            self.overrides_path.parent.mkdir(parents=True, exist_ok=True)
            self.overrides_path.write_text(
                json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
                encoding="utf-8",
            )
            self._overrides = {str(k): str(v) for k, v in data.items() if str(v) in POLICIES}
            self._overrides_mtime_ns = self.overrides_path.stat().st_mtime_ns

    # -- decisions -------------------------------------------------------

    def pre_tls(
        self,
        app: AppIdentity,
        host: str,
        port: int,
        endpoint_rule: Any | None,
    ) -> Decision:
        """Decision before TLS is terminated (CONNECT stage)."""

        app_policy = self.application_policy(app)
        if self.global_bypass(host):
            return Decision("passthrough", "global_bypass", "pre_tls", app_policy=app_policy)
        if app_policy == "bypass_all":
            return Decision("passthrough", "application_bypass_all", "pre_tls", app_policy=app_policy)
        endpoint_bypass = self.endpoint_bypass_host(host)
        if endpoint_bypass is not None and not endpoint_bypass.paths:
            return Decision("passthrough", "endpoint_bypass", "pre_tls", app_policy=app_policy)
        if endpoint_rule is None:
            return Decision("passthrough", "unknown_endpoint", "pre_tls", app_policy=app_policy)
        if app_policy == "bypass_llm":
            return Decision("passthrough", "application_bypass_llm", "pre_tls", app_policy=app_policy)
        return Decision(
            "gateway",
            "known_endpoint_mitm",
            "pre_tls",
            endpoint_id=getattr(endpoint_rule, "id", ""),
            app_policy=app_policy,
        )

    def request(
        self,
        app: AppIdentity,
        match: EndpointMatch | None,
        host: str,
        path: str,
        method: str,
        websocket: bool = False,
    ) -> Decision:
        """Decision after TLS termination, for a concrete HTTP/WS request."""

        app_policy = self.application_policy(app)
        if self.global_bypass(host):
            return Decision("passthrough", "global_bypass", "request", app_policy=app_policy)
        if app_policy == "bypass_all":
            return Decision(
                "passthrough", "application_bypass_all", "request", app_policy=app_policy
            )
        endpoint_bypass = self.endpoint_bypass_request(host, path)
        if endpoint_bypass is not None:
            return Decision(
                "passthrough", "endpoint_bypass", "request", app_policy=app_policy
            )
        if app_policy == "bypass_llm" and match is not None:
            return Decision(
                "passthrough",
                "application_bypass_llm",
                "request",
                endpoint_id=match.endpoint_id,
                app_policy=app_policy,
            )
        if match is None:
            return Decision("passthrough", "unknown_endpoint", "request", app_policy=app_policy)
        if not match.supported_by_gateway:
            return Decision(
                "passthrough",
                "unsupported_adapter",
                "request",
                endpoint_id=match.endpoint_id,
                app_policy=app_policy,
                detail=match.adapter,
            )
        return Decision(
            "gateway",
            "known_endpoint",
            "request",
            endpoint_id=match.endpoint_id,
            app_policy=app_policy,
            request_modified=True,
        )

    def snapshot(self) -> dict[str, Any]:
        self.reload_if_changed()
        with self._lock:
            return {
                "path": str(self.path),
                "global_bypass_hosts": list(self._global_bypass),
                "bypass_endpoints": [
                    {"host": rule.host, "paths": list(rule.paths)}
                    for rule in self._bypass_endpoints
                ],
                "applications": [
                    {
                        "policy": rule.policy,
                        "signing_identifier": rule.signing_identifier,
                        "bundle_id": rule.bundle_id,
                        "executable": rule.executable,
                    }
                    for rule in self._applications
                ],
                "overrides": dict(self._overrides),
            }


def default_policy() -> BypassPolicy:
    return BypassPolicy(data={})
