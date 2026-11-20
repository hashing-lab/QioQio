"""macOS System Proxy inspection, takeover, verification and restoration.

Reads use a Swift helper built on SCDynamicStore / SCPreferences (see
tools/scproxy.swift).  Writes use Apple's SystemConfiguration-backed
`networksetup` CLI, which is the supported mechanism for per-service proxy
changes and works for the current admin user without disabling SIP.

Safety:
  * a complete snapshot is taken before any write;
  * only the selected services are modified;
  * PAC, auto-discovery and bypass domains are preserved during takeover;
  * restore refuses to overwrite a proxy configuration that was changed by the
    user or another program while we were active;
  * SOCKS is snapshotted and restored but not taken over unless a SOCKS
    frontend is enabled (not implemented in this MVP).
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, Iterable, Sequence

from router.config import ROOT, ensure_runtime, runtime_dir

PROXY_KEYS = (
    "HTTPEnable",
    "HTTPProxy",
    "HTTPPort",
    "HTTPSEnable",
    "HTTPSProxy",
    "HTTPSPort",
    "SOCKSEnable",
    "SOCKSProxy",
    "SOCKSPort",
    "ProxyAutoConfigEnable",
    "ProxyAutoConfigURLString",
    "ProxyAutoDiscoveryEnable",
    "ExceptionsList",
)


class SystemProxyError(RuntimeError):
    pass


class ExternalProxyChange(SystemProxyError):
    """The proxy configuration no longer belongs to this router."""


def _strip_internal(value: Any) -> Any:
    if isinstance(value, dict):
        return {
            key: _strip_internal(item)
            for key, item in value.items()
            if not str(key).startswith("__")
        }
    if isinstance(value, list):
        return [_strip_internal(item) for item in value]
    return value


def _boolish(value: Any) -> bool:
    if isinstance(value, bool):
        return value
    if isinstance(value, (int, float)):
        return bool(value)
    return str(value).strip().lower() in ("1", "true", "yes", "on")


def _int(value: Any, default: int = 0) -> int:
    try:
        return int(value)
    except (TypeError, ValueError):
        return default


@dataclass
class Snapshot:
    captured_at: str
    active: dict[str, Any]
    services: list[dict[str, Any]]

    def service(self, name: str) -> dict[str, Any] | None:
        for item in self.services:
            if item.get("name") == name:
                return item
        return None

    def to_dict(self) -> dict[str, Any]:
        return {
            "capturedAt": self.captured_at,
            "active": _strip_internal(self.active),
            "services": [
                {
                    "name": item.get("name", ""),
                    "serviceId": item.get("serviceId", ""),
                    "device": item.get("device", ""),
                    "enabled": item.get("enabled", True),
                    "protocolEnabled": item.get("protocolEnabled", True),
                    "config": _strip_internal(item.get("config") or {}),
                }
                for item in self.services
            ],
        }


class CommandRunner:
    def __init__(self) -> None:
        self.calls: list[list[str]] = []

    def __call__(self, args: Sequence[str], timeout: float = 20.0) -> str:
        self.calls.append(list(args))
        try:
            completed = subprocess.run(
                list(args),
                capture_output=True,
                text=True,
                timeout=timeout,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise SystemProxyError(f"command failed: {args[0]}: {exc}") from exc
        if completed.returncode != 0:
            raise SystemProxyError(
                f"command failed ({completed.returncode}): {' '.join(args)}: "
                f"{(completed.stderr or completed.stdout).strip()[:300]}"
            )
        return completed.stdout


class SystemProxyManager:
    def __init__(
        self,
        runner: Callable[[Sequence[str]], str] | None = None,
        snapshot_loader: Callable[[], dict[str, Any]] | None = None,
        helper: str | Path | None = None,
    ):
        self.run = runner or CommandRunner()
        self._snapshot_loader = snapshot_loader
        self.helper = Path(helper) if helper else runtime_dir() / "bin" / "scproxy"
        self.networksetup = shutil.which("networksetup") or "/usr/sbin/networksetup"

    # -- reading ---------------------------------------------------------

    def _build_helper(self) -> None:
        source = ROOT / "tools" / "scproxy.swift"
        if not source.exists():
            raise SystemProxyError("tools/scproxy.swift missing")
        ensure_runtime()
        self.helper.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            [
                "swiftc",
                "-O",
                str(source),
                "-o",
                str(self.helper),
                "-framework",
                "SystemConfiguration",
                "-framework",
                "Foundation",
            ],
            check=True,
            capture_output=True,
            text=True,
            timeout=120,
        )

    def snapshot(self) -> Snapshot:
        if self._snapshot_loader is not None:
            raw = self._snapshot_loader()
        else:
            if not self.helper.exists():
                self._build_helper()
            try:
                completed = subprocess.run(
                    [str(self.helper), "snapshot"],
                    capture_output=True,
                    text=True,
                    timeout=20,
                )
            except (OSError, subprocess.TimeoutExpired) as exc:
                raise SystemProxyError(f"scproxy failed: {exc}") from exc
            if completed.returncode != 0:
                raise SystemProxyError(f"scproxy failed: {completed.stderr.strip()[:300]}")
            try:
                raw = json.loads(completed.stdout)
            except json.JSONDecodeError as exc:
                raise SystemProxyError("scproxy returned invalid JSON") from exc
        return Snapshot(
            captured_at=str(raw.get("capturedAt") or ""),
            active=_strip_internal(raw.get("active") or {}),
            services=list(raw.get("services") or []),
        )

    def active(self) -> dict[str, Any]:
        if self._snapshot_loader is not None:
            return _strip_internal(self._snapshot_loader().get("active") or {})
        if not self.helper.exists():
            self._build_helper()
        completed = subprocess.run(
            [str(self.helper), "active"], capture_output=True, text=True, timeout=20
        )
        if completed.returncode != 0:
            raise SystemProxyError(f"scproxy active failed: {completed.stderr.strip()[:300]}")
        return _strip_internal(json.loads(completed.stdout).get("active") or {})

    def service_names(self) -> list[str]:
        try:
            text = self.run([self.networksetup, "-listallnetworkservices"])
        except SystemProxyError:
            return [item.get("name", "") for item in self.snapshot().services]
        names: list[str] = []
        for line in text.splitlines():
            line = line.strip()
            if not line or line.startswith("An asterisk"):
                continue
            if line.startswith("*"):
                continue
            names.append(line)
        return names

    def active_service_names(self) -> list[str]:
        """Return the service(s) for the default-route interface."""
        try:
            route = self.run(["/sbin/route", "-n", "get", "default"])
        except SystemProxyError:
            route = ""
        match = re.search(r"^\s*interface:\s*(\S+)", route, re.MULTILINE)
        device = match.group(1) if match else ""
        if not device:
            return []
        try:
            order = self.run([self.networksetup, "-listnetworkserviceorder"])
        except SystemProxyError:
            return []
        current = ""
        found: list[str] = []
        for line in order.splitlines():
            service_match = re.match(r"^\(\d+\)\s+(.+)$", line.strip())
            if service_match:
                current = service_match.group(1).strip()
                continue
            device_match = re.search(r"Device:\s*([^\)]+)", line)
            if current and device_match and device_match.group(1).strip() == device:
                found.append(current)
        return found

    def select_services(self, mode: str = "active") -> list[str]:
        all_names = self.service_names()
        if mode == "all":
            return all_names
        active = self.active_service_names()
        if active:
            return active
        # Fallback: services with a configured proxy dictionary.
        snapshot = self.snapshot()
        configured = [
            item.get("name", "")
            for item in snapshot.services
            if item.get("name") and (item.get("config") or {})
        ]
        return configured or all_names

    # -- writing ---------------------------------------------------------

    def _set_http(self, service: str, host: str, port: int, enabled: bool) -> None:
        if host and port:
            self.run([self.networksetup, "-setwebproxy", service, host, str(port)])
        self.run(
            [self.networksetup, "-setwebproxystate", service, "on" if enabled else "off"]
        )

    def _set_https(self, service: str, host: str, port: int, enabled: bool) -> None:
        if host and port:
            self.run([self.networksetup, "-setsecurewebproxy", service, host, str(port)])
        self.run(
            [self.networksetup, "-setsecurewebproxystate", service, "on" if enabled else "off"]
        )

    def _set_socks(self, service: str, host: str, port: int, enabled: bool) -> None:
        if host and port:
            self.run([self.networksetup, "-setsocksfirewallproxy", service, host, str(port)])
        self.run(
            [self.networksetup, "-setsocksfirewallproxystate", service, "on" if enabled else "off"]
        )

    def _set_pac(self, service: str, url: str, enabled: bool) -> None:
        if url:
            self.run([self.networksetup, "-setautoproxyurl", service, url])
            self.run(
                [self.networksetup, "-setautoproxystate", service, "on" if enabled else "off"]
            )
        else:
            self.run([self.networksetup, "-setautoproxystate", service, "off"])

    def _set_autodiscovery(self, service: str, enabled: bool) -> None:
        self.run(
            [self.networksetup, "-setproxyautodiscovery", service, "on" if enabled else "off"]
        )

    def _set_bypass(self, service: str, domains: Iterable[str]) -> None:
        values = [str(item) for item in domains if str(item)]
        if not values:
            self.run([self.networksetup, "-setproxybypassdomains", service, "Empty"])
        else:
            self.run([self.networksetup, "-setproxybypassdomains", service, *values])

    def apply_takeover(
        self,
        listen_host: str,
        listen_port: int,
        services: Sequence[str] | None = None,
        service_mode: str = "active",
        takeover_socks: bool = False,
        dry_run: bool = False,
    ) -> list[str]:
        if takeover_socks:
            raise SystemProxyError("SOCKS takeover is not implemented in this MVP")
        if listen_host not in ("127.0.0.1", "localhost"):
            raise SystemProxyError("frontend must bind loopback")
        selected = list(services) if services else self.select_services(service_mode)
        if not selected:
            raise SystemProxyError("no network service selected")
        if dry_run:
            return selected
        # Takeover must not leave PAC/auto-discovery winning over the proxy.
        # We preserve them but report a conflict if PAC is active.
        active = self.active()
        if _boolish(active.get("ProxyAutoConfigEnable")) or _boolish(
            active.get("ProxyAutoDiscoveryEnable")
        ):
            raise SystemProxyError(
                "PAC or auto proxy discovery is active; refusing to take over "
                "because the effective route would not be our HTTP proxy"
            )
        for service in selected:
            self._set_https(service, "127.0.0.1", listen_port, True)
            self._set_http(service, "127.0.0.1", listen_port, True)
            # Preserve PAC / discovery / bypass exactly as they were.
        return selected

    def restore(self, snapshot: Snapshot, expected_port: int | None = None) -> None:
        if expected_port is not None:
            active = self.active()
            http_ours = (
                _boolish(active.get("HTTPEnable"))
                and str(active.get("HTTPProxy")) == "127.0.0.1"
                and _int(active.get("HTTPPort")) == expected_port
            )
            https_ours = (
                _boolish(active.get("HTTPSEnable"))
                and str(active.get("HTTPSProxy")) == "127.0.0.1"
                and _int(active.get("HTTPSPort")) == expected_port
            )
            if not (http_ours and https_ours):
                raise ExternalProxyChange(
                    "refusing to restore: one or both active proxy schemes were "
                    "changed by another program"
                )
        for service in snapshot.services:
            name = service.get("name") or ""
            if not name:
                continue
            config = service.get("config") or {}
            if not config:
                continue
            http_enabled = _boolish(config.get("HTTPEnable"))
            https_enabled = _boolish(config.get("HTTPSEnable"))
            socks_enabled = _boolish(config.get("SOCKSEnable"))
            http_host = str(config.get("HTTPProxy") or "")
            https_host = str(config.get("HTTPSProxy") or "")
            socks_host = str(config.get("SOCKSProxy") or "")
            http_port = _int(config.get("HTTPPort"))
            https_port = _int(config.get("HTTPSPort"))
            socks_port = _int(config.get("SOCKSPort"))
            if http_host and http_port:
                self._set_http(name, http_host, http_port, http_enabled)
            elif not http_enabled:
                self.run([self.networksetup, "-setwebproxystate", name, "off"])
            if https_host and https_port:
                self._set_https(name, https_host, https_port, https_enabled)
            elif not https_enabled:
                self.run([self.networksetup, "-setsecurewebproxystate", name, "off"])
            if socks_host and socks_port:
                self._set_socks(name, socks_host, socks_port, socks_enabled)
            elif not socks_enabled:
                self.run([self.networksetup, "-setsocksfirewallproxystate", name, "off"])
            self._set_pac(
                name,
                str(config.get("ProxyAutoConfigURLString") or ""),
                _boolish(config.get("ProxyAutoConfigEnable")),
            )
            self._set_autodiscovery(name, _boolish(config.get("ProxyAutoDiscoveryEnable")))
            self._set_bypass(name, config.get("ExceptionsList") or [])
        time.sleep(0.3)

    # -- verification ----------------------------------------------------

    def verify_active(self, host: str, port: int) -> dict[str, Any]:
        active = self.active()
        checks = {
            "http": _boolish(active.get("HTTPEnable"))
            and str(active.get("HTTPProxy")) == host
            and _int(active.get("HTTPPort")) == port,
            "https": _boolish(active.get("HTTPSEnable"))
            and str(active.get("HTTPSProxy")) == host
            and _int(active.get("HTTPSPort")) == port,
        }
        return {
            "ok": checks["http"] and checks["https"],
            "checks": checks,
            "active": active,
        }

    def is_ours(self, port: int) -> bool:
        active = self.active()
        return (
            _boolish(active.get("HTTPEnable"))
            and str(active.get("HTTPProxy")) == "127.0.0.1"
            and _int(active.get("HTTPPort")) == port
        ) or (
            _boolish(active.get("HTTPSEnable"))
            and str(active.get("HTTPSProxy")) == "127.0.0.1"
            and _int(active.get("HTTPSPort")) == port
        )

    def external_change(self, port: int) -> bool:
        active = self.active()
        for scheme in ("HTTP", "HTTPS"):
            if _boolish(active.get(f"{scheme}Enable")):
                if str(active.get(f"{scheme}Proxy")) != "127.0.0.1":
                    return True
                if _int(active.get(f"{scheme}Port")) != port:
                    return True
        return False

    def matches_snapshot(self, snapshot: Snapshot) -> bool:
        """Compare the effective proxy dictionary with the pre-takeover one."""
        active = self.active()
        expected = snapshot.active
        for key in (
            "HTTPEnable",
            "HTTPProxy",
            "HTTPPort",
            "HTTPSEnable",
            "HTTPSProxy",
            "HTTPSPort",
            "SOCKSEnable",
            "SOCKSProxy",
            "SOCKSPort",
            "ProxyAutoConfigEnable",
            "ProxyAutoConfigURLString",
            "ProxyAutoDiscoveryEnable",
        ):
            if key not in expected:
                # Missing keys mean "not configured"; don't fail on an
                # equivalent explicit zero/false added by SystemConfiguration.
                if key in ("ProxyAutoConfigEnable", "ProxyAutoDiscoveryEnable") and not active.get(key):
                    continue
                if active.get(key) not in (None, "", 0):
                    return False
                continue
            if expected.get(key) != active.get(key):
                return False
        return True

    def diff(self, snapshot: Snapshot) -> list[dict[str, Any]]:
        current = self.snapshot()
        before = {item.get("name"): item.get("config") or {} for item in snapshot.services}
        after = {item.get("name"): item.get("config") or {} for item in current.services}
        changes: list[dict[str, Any]] = []
        for name in sorted(set(before) | set(after)):
            left = before.get(name) or {}
            right = after.get(name) or {}
            for key in PROXY_KEYS:
                if left.get(key) != right.get(key):
                    changes.append(
                        {
                            "service": name,
                            "key": key,
                            "before": left.get(key),
                            "after": right.get(key),
                        }
                    )
        return changes
