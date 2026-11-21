"""macOS System Proxy inspection, takeover, verification and restoration.

Reads use a Swift helper built on SCDynamicStore / SCPreferences (see
tools/scproxy.swift).  Writes use Apple's SystemConfiguration-backed
`networksetup` CLI, which is the supported mechanism for per-service proxy
changes and works for the current admin user without disabling SIP.

Safety (stage 5 productization):
  * the effective proxy dictionary (``SCDynamicStoreCopyProxies``) and the
    persistent per-service configuration (``SCPreferences`` /
    ``SCNetworkService``) are always kept apart; snapshots capture both for
    every network service, while writes touch only the selected services;
  * a complete snapshot is taken before any write and is the rollback source;
  * ``apply_takeover`` is per-service atomic: a failure on service N rolls
    back services 1..N-1 before raising;
  * PAC / auto proxy discovery (WPAD) cannot be safely merged with an
    explicit proxy takeover — takeover is refused, never silently disabled;
  * SOCKS can only be taken over when the SOCKS5 frontend actually listens
    (the caller passes its port; an empty port is refused so the system is
    never pointed at a dead entry);
  * restore refuses to overwrite a proxy configuration that was changed by
    the user or another program while we were active
    (``matches_applied`` = "current equals lastAppliedSnapshot");
  * SOCKS is snapshotted and restored in every case.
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
        socks_host: str = "127.0.0.1",
        socks_port: int = 0,
        dry_run: bool = False,
        snapshot: Snapshot | None = None,
    ) -> list[str]:
        """Apply HTTP/HTTPS (and optionally SOCKS) takeover per service, atomically.

        Any failure rolls back the services that were already modified (from
        ``snapshot`` — a fresh one is captured when not supplied) before
        raising, so the system is never left half-pointed at the router.
        """
        if listen_host not in ("127.0.0.1", "localhost"):
            raise SystemProxyError("frontend must bind loopback")
        if takeover_socks and (not socks_host or not 1 <= int(socks_port) <= 65535):
            # Never point the system SOCKS setting at an empty/dead port.
            raise SystemProxyError(
                "SOCKS takeover requires a listening SOCKS5 frontend port"
            )
        selected = list(services) if services else self.select_services(service_mode)
        if not selected:
            raise SystemProxyError("no network service selected")
        if dry_run:
            return selected
        source = snapshot if snapshot is not None else self.snapshot()
        # Takeover must not leave PAC/auto-discovery winning over the proxy.
        # We preserve them but refuse when they are active — effective route
        # would not be our explicit proxy (stage 5 §A).
        self._assert_no_pac_conflict(source, selected)
        applied: list[str] = []
        try:
            for service in selected:
                self._set_https(service, "127.0.0.1", listen_port, True)
                self._set_http(service, "127.0.0.1", listen_port, True)
                if takeover_socks:
                    self._set_socks(service, socks_host, int(socks_port), True)
                # Preserve PAC / discovery / bypass exactly as they were.
                applied.append(service)
            return selected
        except Exception:
            rollback_errors: list[str] = []
            for name in applied:
                original = source.service(name)
                if original is None:
                    continue
                try:
                    self.restore_service(name, original.get("config") or {})
                except Exception as exc:  # noqa: BLE001
                    rollback_errors.append(f"{name}: {exc}")
            if rollback_errors:
                raise SystemProxyError(
                    "takeover failed and partial rollback failed: "
                    + "; ".join(rollback_errors)
                ) from None
            raise

    def _assert_no_pac_conflict(self, snapshot: Snapshot, selected: Sequence[str]) -> None:
        """Refuse takeover when PAC/WPAD is active on the effective dictionary
        or on the persistent configuration of any selected service."""
        active = snapshot.active
        if _boolish(active.get("ProxyAutoConfigEnable")) or _boolish(
            active.get("ProxyAutoDiscoveryEnable")
        ):
            raise SystemProxyError(
                "PAC or auto proxy discovery is active; refusing to take over "
                "because the effective route would not be our HTTP proxy"
            )
        for name in selected:
            service = snapshot.service(name)
            if service is None:
                continue
            config = service.get("config") or {}
            if _boolish(config.get("ProxyAutoConfigEnable")) or _boolish(
                config.get("ProxyAutoDiscoveryEnable")
            ):
                raise SystemProxyError(
                    f"PAC or auto proxy discovery is configured on network "
                    f"service {name!r}; refusing to take over because it could "
                    f"not be preserved safely"
                )

    def restore_service(self, name: str, config: dict[str, Any]) -> None:
        """Restore one service's persistent proxy configuration from a snapshot."""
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

    def restore(
        self,
        snapshot: Snapshot,
        expected_port: int | None = None,
        socks_port: int | None = None,
    ) -> None:
        """Restore a snapshot; refuse unless the current state is still ours.

        ``expected_port``/``socks_port`` are the ports of the *last applied*
        takeover.  When they are given and any applied scheme no longer points
        at them, another program owns the proxy: raise ``ExternalProxyChange``
        instead of overwriting the user's settings.
        """
        if expected_port is not None or socks_port is not None:
            active = self.active()
            if expected_port is not None:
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
            if socks_port is not None:
                socks_ours = (
                    _boolish(active.get("SOCKSEnable"))
                    and str(active.get("SOCKSProxy")) == "127.0.0.1"
                    and _int(active.get("SOCKSPort")) == socks_port
                )
                if not socks_ours:
                    raise ExternalProxyChange(
                        "refusing to restore: the SOCKS proxy was changed by "
                        "another program"
                    )
        for service in snapshot.services:
            name = service.get("name") or ""
            if not name:
                continue
            config = service.get("config") or {}
            if not config:
                continue
            self.restore_service(name, config)
        time.sleep(0.3)

    # -- verification ----------------------------------------------------

    def verify_active(self, host: str, port: int, socks_port: int | None = None) -> dict[str, Any]:
        active = self.active()
        checks = {
            "http": _boolish(active.get("HTTPEnable"))
            and str(active.get("HTTPProxy")) == host
            and _int(active.get("HTTPPort")) == port,
            "https": _boolish(active.get("HTTPSEnable"))
            and str(active.get("HTTPSProxy")) == host
            and _int(active.get("HTTPSPort")) == port,
        }
        if socks_port is not None:
            checks["socks"] = (
                _boolish(active.get("SOCKSEnable"))
                and str(active.get("SOCKSProxy")) == host
                and _int(active.get("SOCKSPort")) == socks_port
            )
        return {
            "ok": all(checks.values()),
            "checks": checks,
            "active": active,
        }

    def matches_applied(
        self, host: str, port: int, socks_port: int | None = None
    ) -> bool:
        """True when the current state still equals the last applied takeover.

        This is the "current == lastAppliedSnapshot" guard: HTTP and HTTPS
        (the schemes takeover always writes) must still point at
        ``host:port``; SOCKS additionally when it was taken over.  A PAC or
        auto proxy discovery enabled *after* takeover would win over the
        explicit proxy, so it is treated as a foreign change too.
        """

        active = self.active()
        applied = {
            "http": _boolish(active.get("HTTPEnable"))
            and str(active.get("HTTPProxy")) == host
            and _int(active.get("HTTPPort")) == port,
            "https": _boolish(active.get("HTTPSEnable"))
            and str(active.get("HTTPSProxy")) == host
            and _int(active.get("HTTPSPort")) == port,
        }
        if socks_port is not None:
            applied["socks"] = (
                _boolish(active.get("SOCKSEnable"))
                and str(active.get("SOCKSProxy")) == host
                and _int(active.get("SOCKSPort")) == socks_port
            )
        if not all(applied.values()):
            return False
        if _boolish(active.get("ProxyAutoConfigEnable")) or _boolish(
            active.get("ProxyAutoDiscoveryEnable")
        ):
            return False
        return True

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
