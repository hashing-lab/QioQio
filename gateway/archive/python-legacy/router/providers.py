"""Provider registry, keychain-backed key store and route-time fallback.

Stage 4 task book §D:

* Provider metadata carries protocol/baseURL/hosts/enabled/health.  Provider
  keys are NEVER part of the config file — they live in the macOS Keychain
  (real store) or an in-memory mock (tests).  Every API/snapshot view reports
  only ``keyStored``/``keyUpdatedAt``; key material is never echoed, logged or
  persisted by this module.
* Model/provider routing stays manual/static (model_selection.py); this module
  only resolves the provider side of a ``route`` action, including a safe
  fallback that can only fire at route time — i.e. before anything was sent
  upstream.  A request that may already have been accepted by an upstream must
  never be retried or re-pointed at another provider (ARCH §7).
"""

from __future__ import annotations

import json
import os
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

from router.config import config_dir, read_json

HEALTH_STATES = ("ok", "degraded", "down", "unknown")

PROTOCOLS = ("anthropic", "openai-chat", "openai-responses", "gemini", "openai-compat")

# Adapter (endpoint registry) -> compatible provider protocols.  A route rule
# may only target a provider whose protocol matches the endpoint adapter.
ADAPTER_PROTOCOL_COMPAT = {
    "openai_chat": ("openai-chat", "openai-compat"),
    "openai_compat": ("openai-compat", "openai-chat"),
    "openai_responses": ("openai-responses",),
    "anthropic_messages": ("anthropic",),
}


def providers_file() -> Path:
    return Path(os.environ.get("AGENT_ROUTER_PROVIDERS", config_dir() / "providers.json"))


DEFAULT_PROVIDERS: list[dict[str, Any]] = [
    {
        "id": "mock",
        "name": "QioQio Mock Provider",
        "baseUrl": "http://127.0.0.1:8787",
        "protocol": "openai-compat",
        "hosts": ["127.0.0.1"],
        "enabled": True,
        "local": True,
        "health": "ok",
    }
]


@dataclass(frozen=True)
class Provider:
    id: str
    name: str
    base_url: str
    protocol: str
    hosts: tuple[str, ...] = ()
    enabled: bool = True
    local: bool = False
    health: str = "unknown"

    def __post_init__(self) -> None:
        if self.protocol not in PROTOCOLS:
            raise ValueError(f"provider protocol must be one of {PROTOCOLS}")
        if self.health not in HEALTH_STATES:
            raise ValueError(f"provider health must be one of {HEALTH_STATES}")

    @property
    def usable(self) -> bool:
        return self.enabled and self.health != "down"

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "name": self.name,
            "baseUrl": self.base_url,
            "protocol": self.protocol,
            "hosts": list(self.hosts),
            "enabled": self.enabled,
            "local": self.local,
            "health": self.health,
        }

    @classmethod
    def from_dict(cls, raw: Any) -> "Provider":
        if not isinstance(raw, dict) or not str(raw.get("id") or "").strip():
            raise ValueError("provider needs a non-empty id")
        return cls(
            id=str(raw["id"]).strip(),
            name=str(raw.get("name") or raw["id"])[:120],
            base_url=str(raw.get("baseUrl") or ""),
            protocol=str(raw.get("protocol") or "openai-compat"),
            hosts=tuple(str(item) for item in (raw.get("hosts") or []) if item),
            enabled=bool(raw.get("enabled", True)),
            local=bool(raw.get("local", False)),
            health=str(raw.get("health") or "unknown"),
        )


@dataclass(frozen=True)
class RouteTarget:
    """Result of route-time provider resolution."""

    provider: str
    model: str
    fallback: dict[str, str] | None = None
    note: str = ""


class KeyStoreError(RuntimeError):
    pass


class InMemoryKeyStore:
    """Mock key store for tests and offline runs.  Never persisted."""

    service = "mock"

    def __init__(self) -> None:
        self._keys: dict[str, tuple[str, float]] = {}

    def set_key(self, provider_id: str, key: str) -> float:
        if not provider_id or not key:
            raise KeyStoreError("provider id and key are required")
        stored_at = time.time()
        self._keys[provider_id] = (key, stored_at)
        return stored_at

    def delete_key(self, provider_id: str) -> bool:
        return self._keys.pop(provider_id, None) is not None

    def has_key(self, provider_id: str) -> bool:
        return provider_id in self._keys

    def key_updated_at(self, provider_id: str) -> float | None:
        entry = self._keys.get(provider_id)
        return entry[1] if entry else None


class MacOSKeychainStore:
    """macOS Keychain store via the ``security`` CLI.

    The key never appears in argv (passed via stdin), stdout, logs or config.
    This store is intentionally NOT exercised by the automated test suite:
    writing to the user's real Keychain is a user-authorized operation.  Tests
    inject a fake runner or use InMemoryKeyStore.
    """

    service = "QioQio.ProviderKeys"

    def __init__(self, runner: Callable[..., subprocess.CompletedProcess] | None = None):
        self._run = runner or self._default_run

    @staticmethod
    def _default_run(argv: list[str], input_text: str = "") -> subprocess.CompletedProcess:
        return subprocess.run(
            argv,
            input=input_text,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )

    def set_key(self, provider_id: str, key: str) -> float:
        if not provider_id or not key:
            raise KeyStoreError("provider id and key are required")
        result = self._run(
            [
                "security",
                "add-generic-password",
                "-U",  # update in place if present
                "-s",
                self.service,
                "-a",
                provider_id,
                "-w",  # read the secret from stdin, never argv
            ],
            input_text=key,
        )
        if result.returncode != 0:
            raise KeyStoreError(f"keychain write failed: {(result.stderr or '').strip()[:200]}")
        return time.time()

    def delete_key(self, provider_id: str) -> bool:
        result = self._run(
            ["security", "delete-generic-password", "-s", self.service, "-a", provider_id],
        )
        return result.returncode == 0

    def has_key(self, provider_id: str) -> bool:
        result = self._run(
            ["security", "find-generic-password", "-s", self.service, "-a", provider_id],
        )
        return result.returncode == 0

    def key_updated_at(self, provider_id: str) -> float | None:
        # The Keychain does not expose a per-item timestamp through `security`;
        # creation date would need parsing of the (localized) human output.
        # Report presence only; callers fall back to the registry's own
        # metadata for "when".
        return None


class ProviderRegistry:
    """Hot-reloadable provider metadata table (``providers.json``).

    Snapshot output never contains key material — only ``keyStored`` booleans
    sourced from the injected :class:`InMemoryKeyStore` /
    :class:`MacOSKeychainStore`.
    """

    def __init__(
        self,
        path: str | Path | None = None,
        data: dict[str, Any] | None = None,
        keystore: InMemoryKeyStore | MacOSKeychainStore | None = None,
    ):
        self.path = Path(path) if path else providers_file()
        self.keystore = keystore if keystore is not None else InMemoryKeyStore()
        self._lock = threading.RLock()
        self._mtime_ns: int | None = None
        self._providers: dict[str, Provider] = {}
        self._static = data is not None
        if data is not None:
            self._apply(data)
        else:
            self.reload(force=True)

    # -- persistence -------------------------------------------------------

    def _apply(self, data: dict[str, Any]) -> None:
        raw = data.get("providers") if isinstance(data, dict) else None
        if raw is None and isinstance(data, dict) and "providers" not in data:
            raw = DEFAULT_PROVIDERS
        providers: dict[str, Provider] = {}
        for item in raw or []:
            if isinstance(item, dict):
                provider = Provider.from_dict(item)
                providers[provider.id] = provider
        with self._lock:
            self._providers = providers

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
        data = read_json(self.path, None)
        if data is None:
            if force:
                self._apply({})
            return False
        self._apply(data)
        self._mtime_ns = mtime
        return True

    def reload_if_changed(self) -> None:
        if not self._static:
            self.reload()

    def _document(self) -> dict[str, Any]:
        with self._lock:
            return {
                "version": 1,
                "providers": [
                    provider.to_dict() for provider in sorted(self._providers.values(), key=lambda p: p.id)
                ],
            }

    def save(self) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        payload = json.dumps(self._document(), ensure_ascii=False, indent=2) + "\n"
        tmp = self.path.with_suffix(self.path.suffix + ".tmp")
        tmp.write_text(payload, encoding="utf-8")
        os.chmod(tmp, 0o600)
        tmp.replace(self.path)
        self._mtime_ns = self.path.stat().st_mtime_ns

    # -- queries -----------------------------------------------------------

    def get(self, provider_id: str) -> Provider | None:
        self.reload_if_changed()
        with self._lock:
            return self._providers.get(provider_id)

    def list(self) -> tuple[Provider, ...]:
        self.reload_if_changed()
        with self._lock:
            return tuple(sorted(self._providers.values(), key=lambda p: p.id))

    # -- mutations ----------------------------------------------------------

    def upsert(self, raw: dict[str, Any]) -> Provider:
        provider = Provider.from_dict(raw)
        with self._lock:
            self.reload_if_changed()
            self._providers[provider.id] = provider
            if not self._static:
                self.save()
            return provider

    def patch(self, provider_id: str, patch: dict[str, Any]) -> Provider | None:
        with self._lock:
            self.reload_if_changed()
            existing = self._providers.get(provider_id)
            if existing is None:
                return None
            merged = existing.to_dict()
            for key, value in patch.items():
                if key in ("id",):
                    continue
                if key == "baseUrl":
                    merged["baseUrl"] = str(value)
                elif key == "name":
                    merged["name"] = str(value)[:120]
                elif key == "protocol":
                    merged["protocol"] = str(value)
                elif key == "hosts":
                    merged["hosts"] = [str(item) for item in value or []]
                elif key == "enabled":
                    merged["enabled"] = bool(value)
                elif key == "local":
                    merged["local"] = bool(value)
                elif key == "health":
                    merged["health"] = str(value)
            updated = Provider.from_dict(merged)
            self._providers[provider_id] = updated
            if not self._static:
                self.save()
            return updated

    def delete(self, provider_id: str) -> bool:
        with self._lock:
            self.reload_if_changed()
            if provider_id not in self._providers:
                return False
            del self._providers[provider_id]
            if not self._static:
                self.save()
            return True

    def mark_health(self, provider_id: str, health: str) -> Provider | None:
        if health not in HEALTH_STATES:
            raise ValueError(f"health must be one of {HEALTH_STATES}")
        return self.patch(provider_id, {"health": health})

    # -- keys (metadata only; never the secret) ------------------------------

    def set_key(self, provider_id: str, key: str) -> None:
        if self.get(provider_id) is None:
            raise KeyError(provider_id)
        self.keystore.set_key(provider_id, key)

    def delete_key(self, provider_id: str) -> bool:
        return self.keystore.delete_key(provider_id)

    def key_stored(self, provider_id: str) -> bool:
        try:
            return self.keystore.has_key(provider_id)
        except KeyStoreError:
            return False

    def snapshot(self) -> dict[str, Any]:
        self.reload_if_changed()
        with self._lock:
            providers = sorted(self._providers.values(), key=lambda p: p.id)
        out: list[dict[str, Any]] = []
        for provider in providers:
            data = provider.to_dict()
            data["keyStored"] = self.key_stored(provider.id)
            updated_at = None
            try:
                updated_at = self.keystore.key_updated_at(provider.id)
            except KeyStoreError:
                updated_at = None
            data["keyUpdatedAt"] = updated_at
            out.append(data)
        return {"version": 1, "providers": out, "path": str(self.path)}

    # -- route-time resolution ------------------------------------------------

    def resolve_route(self, action: Any) -> RouteTarget | None:
        """Resolve a ``route`` action to a usable provider (route time only).

        Returns ``None`` when neither the configured provider nor the fallback
        is usable; callers must degrade to ``keep`` instead of rewriting.
        Because this runs strictly before a request is forwarded, it can never
        retry or re-point something already accepted upstream (ARCH §7).
        """
        self.reload_if_changed()
        requested = getattr(action, "provider", "") or ""
        model = getattr(action, "model", "")
        fallback_id = getattr(action, "fallback_provider", "") or ""
        primary = self.get(requested) if requested else None
        if primary is None and requested:
            # Unknown provider id: nothing safe to pick automatically.
            return None
        if primary is not None and primary.usable:
            return RouteTarget(provider=primary.id, model=model, note="primary provider usable")
        primary_id = primary.id if primary is not None else requested
        fallback = self.get(fallback_id) if fallback_id else None
        if fallback is not None and fallback.usable and fallback.id != primary_id:
            return RouteTarget(
                provider=fallback.id,
                model=model,
                fallback={
                    "from": primary_id or "(none)",
                    "to": fallback.id,
                    "reason": f"provider_unavailable:{primary.health if primary else 'missing'}",
                },
                note="primary provider unavailable; explicit fallback used",
            )
        return None


def default_registry(keystore: InMemoryKeyStore | MacOSKeychainStore | None = None) -> ProviderRegistry:
    return ProviderRegistry(data={"providers": DEFAULT_PROVIDERS}, keystore=keystore)


def production_keystore() -> MacOSKeychainStore | InMemoryKeyStore:
    """Keystore for the *production* daemon wiring (ARCH §10 / contract §3.8).

    Provider keys must land in the real macOS Keychain, not an in-process
    dict that dies with the daemon.  Automation (isolated test environments,
    CI) sets ``QIOQIO_KEYSTORE=memory`` so the user's login keychain is never
    touched; the default is the real ``security``-based store.
    """

    if os.environ.get("QIOQIO_KEYSTORE", "").strip().lower() in ("memory", "inmemory", "in_memory"):
        return InMemoryKeyStore()
    return MacOSKeychainStore()
