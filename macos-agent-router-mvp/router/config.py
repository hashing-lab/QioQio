"""Filesystem layout and small config helpers for the router runtime.

Stage 1 additions:
  * ``~/Library/Application Support/QioQio/config.json`` is the single
    persistent configuration location (``QIOQIO_APP_SUPPORT`` overrides it for
    tests).  The file carries a ``schemaVersion`` so old files can be migrated
    without silently dropping unknown fields.
  * ``PortsConfig`` implements the port contract from
    ``docs/implementation/00-port-map.md`` (defaults 18080/18081/8787/18082/
    18083, launch pool 18100-18199, loopback-only).
"""

from __future__ import annotations

import json
import os
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]

QIOQIO_CONFIG_SCHEMA_VERSION = 1

# POST /api/launch must be fail-closed (contract §D: no arbitrary-execution
# API).  An *absent* ``security.launchAllowlist`` key defaults to the two
# console agents the product launches; an explicit empty list means deny-all.
DEFAULT_LAUNCH_ALLOWLIST = ("codex", "claude")


def runtime_dir() -> Path:
    base = os.environ.get("AGENT_ROUTER_RUNTIME")
    if base:
        return Path(base).expanduser().resolve() / "router"
    return ROOT / ".runtime" / "router"


def config_dir() -> Path:
    base = os.environ.get("AGENT_ROUTER_CONFIG_DIR")
    if base:
        return Path(base).expanduser().resolve()
    return ROOT / "config"


def ensure_runtime() -> Path:
    path = runtime_dir()
    for sub in ("bin", "logs", "state", "config", "launch"):
        (path / sub).mkdir(parents=True, exist_ok=True)
    return path


def state_path(name: str) -> Path:
    return runtime_dir() / "state" / name


def log_path(name: str) -> Path:
    return runtime_dir() / "logs" / name


def endpoints_file() -> Path:
    return Path(os.environ.get("AGENT_ROUTER_ENDPOINTS", config_dir() / "endpoints.json"))


def policy_file() -> Path:
    return Path(os.environ.get("AGENT_ROUTER_POLICY", config_dir() / "policy.json"))


def policy_overrides_file() -> Path:
    return state_path("policy-overrides.json")


def recovery_journal_file() -> Path:
    return state_path("recovery.json")


def router_state_file() -> Path:
    return state_path("router.json")


def internal_token_file() -> Path:
    return state_path("internal-token")


def discovery_log_file() -> Path:
    return state_path("discovery.jsonl")


def launch_registry_file() -> Path:
    return state_path("launch-sessions.json")


def atomic_write_json(path: Path, payload: Any, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=path.name + ".", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, ensure_ascii=False, indent=2, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    finally:
        try:
            os.unlink(tmp)
        except FileNotFoundError:
            pass


def read_json(path: Path, default: Any = None) -> Any:
    try:
        with path.open("r", encoding="utf-8") as handle:
            return json.load(handle)
    except (FileNotFoundError, json.JSONDecodeError, OSError):
        return default


def write_text_private(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    os.chmod(path, 0o600)


# -- QioQio product configuration (Stage 1) ---------------------------------


def app_support_dir() -> Path:
    """Product config root; ``QIOQIO_APP_SUPPORT`` isolates it for tests."""
    base = os.environ.get("QIOQIO_APP_SUPPORT")
    if base:
        return Path(base).expanduser().resolve()
    return Path.home() / "Library" / "Application Support" / "QioQio"


def qioqio_config_file() -> Path:
    return app_support_dir() / "config.json"


def control_token_file() -> Path:
    return state_path("control-api-token")


def daemon_lock_file() -> Path:
    return state_path("daemon.lock")


@dataclass
class PortsConfig:
    """Port contract; see docs/implementation/00-port-map.md §1/§3.

    Numbers are defaults, never hardcoded call sites.  Hosts are always
    127.0.0.1 and not configurable.
    """

    frontend: int = 18080
    mitm: int = 18081
    gateway: int = 8787
    control: int = 18082
    socks: int = 18083
    socks_enabled: bool = False
    launch_pool: tuple[int, int] = (18100, 18199)
    upstream: str = "auto"

    SERVICE_PORTS = ("frontend", "mitm", "gateway", "control", "socks")

    def to_dict(self) -> dict[str, Any]:
        return {
            "frontend": self.frontend,
            "mitm": self.mitm,
            "gateway": self.gateway,
            "control": self.control,
            "socks": self.socks,
            "socksEnabled": self.socks_enabled,
            "launchPool": [self.launch_pool[0], self.launch_pool[1]],
            "upstream": self.upstream,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "PortsConfig":
        pool = data.get("launchPool") or []
        return cls(
            frontend=int(data.get("frontend", 18080)),
            mitm=int(data.get("mitm", 18081)),
            gateway=int(data.get("gateway", 8787)),
            control=int(data.get("control", 18082)),
            socks=int(data.get("socks", 18083)),
            socks_enabled=bool(data.get("socksEnabled", False)),
            launch_pool=(int(pool[0]), int(pool[1])) if len(pool) == 2 else (18100, 18199),
            upstream=str(data.get("upstream", "auto")),
        )

    def validate(self) -> None:
        """Raise ValueError on contract violations (00-port-map.md §3)."""
        service_values = {
            name: int(getattr(self, name)) for name in self.SERVICE_PORTS
        }
        for name, port in service_values.items():
            if not 1024 <= port <= 65535:
                raise ValueError(f"port {name}={port} outside 1024-65535")
        seen: dict[int, str] = {}
        for name, port in service_values.items():
            if port in seen:
                raise ValueError(
                    f"port conflict: {name} and {seen[port]} both use {port}"
                )
            seen[port] = name
        low, high = int(self.launch_pool[0]), int(self.launch_pool[1])
        if not 1024 <= low <= high <= 65535:
            raise ValueError(f"launchPool [{low},{high}] invalid")
        for name, port in service_values.items():
            if name == "socks" and not self.socks_enabled:
                continue
            if low <= port <= high:
                raise ValueError(f"port {name}={port} falls inside launchPool [{low},{high}]")
        self._validate_upstream(service_values)

    def _validate_upstream(self, service_values: dict[str, int]) -> None:
        value = str(self.upstream or "auto").strip()
        if value in ("", "auto", "none"):
            return
        parts = urlsplit(value)
        if parts.scheme != "http" or not parts.hostname or not parts.port:
            raise ValueError("upstream must be auto, none, or http://host:port")
        for name in ("frontend", "mitm", "socks"):
            if service_values[name] == parts.port:
                raise ValueError(
                    f"upstream port {parts.port} collides with {name} port"
                )


@dataclass
class QioqioConfig:
    """Root of the persisted product configuration."""

    ports: PortsConfig = field(default_factory=PortsConfig)
    launch_at_login: bool = False
    launch_allowlist: list[str] = field(default_factory=lambda: list(DEFAULT_LAUNCH_ALLOWLIST))
    rate_limit_per_minute: int = 240
    schema_version: int = QIOQIO_CONFIG_SCHEMA_VERSION
    unknown: dict[str, Any] = field(default_factory=dict)

    def to_dict(self) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "schemaVersion": self.schema_version,
            "ports": self.ports.to_dict(),
            "launchAtLogin": self.launch_at_login,
            "security": {
                "launchAllowlist": list(self.launch_allowlist),
                "rateLimitPerMinute": int(self.rate_limit_per_minute),
            },
        }
        # Unknown fields are preserved verbatim so nothing is silently lost.
        for key, value in self.unknown.items():
            payload.setdefault(key, value)
        return payload

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "QioqioConfig":
        security = data.get("security") or {}
        known = {
            "schemaVersion",
            "ports",
            "launchAtLogin",
            "security",
        }
        # Absent key → product default (codex/claude); an explicit empty list
        # is the user's deliberate deny-all (POST /api/launch refuses).
        raw_allowlist = security.get("launchAllowlist")
        if raw_allowlist is None:
            allowlist = list(DEFAULT_LAUNCH_ALLOWLIST)
        else:
            allowlist = [str(item) for item in raw_allowlist or []]
        return cls(
            ports=PortsConfig.from_dict(data.get("ports") or {}),
            launch_at_login=bool(data.get("launchAtLogin", False)),
            launch_allowlist=allowlist,
            rate_limit_per_minute=int(security.get("rateLimitPerMinute", 240)),
            schema_version=int(data.get("schemaVersion") or 0),
            unknown={k: v for k, v in data.items() if k not in known},
        )


def migrate_qioqio_config(data: dict[str, Any]) -> tuple[QioqioConfig, list[str]]:
    """Migrate an older configuration document to the current schema.

    Returns the config plus human-readable notes.  Unknown fields are kept
    (QioqioConfig.unknown) so a v0 document round-trips without loss.
    """
    notes: list[str] = []
    version = int(data.get("schemaVersion") or 0)
    if version < 1:
        notes.append("migrated schemaVersion 0 -> 1")
        ports = data.get("ports")
        if isinstance(ports, dict):
            legacy_port = ports.get("port")
            if legacy_port is not None and "frontend" not in ports:
                ports.pop("port", None)
                if int(legacy_port) in (7890, 7891, 8899):
                    # The old prototype defaulted to a Clash upstream port;
                    # never map it onto a QioQio listen port (ARCH §11).
                    notes.append(f"dropped legacy ports.port={legacy_port} (Clash upstream collision)")
                else:
                    ports["frontend"] = legacy_port
                    notes.append("mapped legacy ports.port -> ports.frontend")
    config = QioqioConfig.from_dict(data)
    config.schema_version = QIOQIO_CONFIG_SCHEMA_VERSION
    try:
        config.ports.validate()
    except ValueError as exc:
        notes.append(f"migrated config kept invalid values aside: {exc}")
    return config, notes


def load_qioqio_config(path: Path | None = None) -> tuple[QioqioConfig, list[str]]:
    """Load config.json with migration and corruption recovery.

    A corrupt document is quarantined as ``config.json.corrupt-<epoch>`` and
    defaults are returned; the original bytes are never overwritten silently.
    """
    file_path = path or qioqio_config_file()
    data = read_json(file_path, None)
    if data is None:
        if file_path.exists():
            # Unreadable/corrupt JSON: quarantine and start fresh.
            quarantine = file_path.parent / f"{file_path.name}.corrupt-{int(time.time())}"
            try:
                os.replace(file_path, quarantine)
                notes = [f"quarantined corrupt config to {quarantine.name}"]
                config = QioqioConfig()
                save_qioqio_config(config, file_path)
                return config, notes
            except OSError:
                return QioqioConfig(), ["config corrupt and could not be quarantined"]
        return QioqioConfig(), []
    if not isinstance(data, dict):
        return QioqioConfig(), ["config root was not an object; using defaults"]
    return migrate_qioqio_config(data)


def save_qioqio_config(config: QioqioConfig, path: Path | None = None) -> Path:
    file_path = path or qioqio_config_file()
    atomic_write_json(file_path, config.to_dict())
    return file_path
