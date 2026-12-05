"""Process discovery records for the control API.

The storage is an append-only JSONL event log; readers aggregate by stable
application key.  It is intentionally simple and crash-safe enough for an MVP,
and never contains prompts, headers, or credentials.

Stage 6 (process discovery registry, contract §1.3/§3.3):

* Records carry both the legacy shape (``applicationId``/``executablePath``/…)
  and the canonical ``Agent`` fields as additive keys (``id``/``path``/``kind``/
  ``running``/``pids``/``ingressSources``/``attribution``/``pinned``/
  ``hiddenFromDock``/``strategyOverride``/…).
* Unknown sources stay Unknown: they are keyed by their diagnostic fallback
  (``pid:<pid>:<start>`` from AppIdentity) and never inherit another
  application's identity.  ``unknown_processes()`` feeds
  ``GET /api/agents/unknown``.
* ``running`` is verified live (PID liveness + start time), so an installed
  app that produced traffic once is not reported as running (task C), and a
  reused PID is flagged instead of silently matching.
* UI metadata (``pinned``/``hiddenFromDock``/``ignored``/display name/kind)
  lives in a small JSON sidecar next to the log, written atomically.
"""

from __future__ import annotations

import fcntl
import hashlib
import json
import threading
import time
from pathlib import Path
from typing import Any

from router.config import atomic_write_json, discovery_log_file, read_json, state_path
from router.policy import AppIdentity, BypassPolicy
from router.process_info import verify_process


def application_id(identity: AppIdentity) -> str:
    digest = hashlib.sha1(identity.stable_key.encode("utf-8")).hexdigest()[:16]
    return "app-" + digest


# Identity source vocabulary (stage-6 task A).  ``network_extension`` is the
# transparent-proxy/local-capture path: metadata only, never authoritative.
KNOWN_SOURCES = (
    "console_launch",
    "cli_wrapper",
    "network_extension",
    "socket_attribution",
    "manual",
    "unknown",
)

# Attribution source -> ingress mode (contract §1.2).  ``manual``/``unknown``
# prove nothing about an ingress, so they contribute no mode.
SOURCE_TO_INGRESS = {
    "console_launch": "console_launch",
    "cli_wrapper": "cli_wrapper",
    "socket_attribution": "system_proxy",
    "network_extension": "network_extension",
}

AGENT_KINDS = ("app", "cli", "custom", "unknown")
METADATA_FIELDS = ("pinned", "hiddenFromDock", "ignored", "name", "kind")
_PID_SAMPLE_LIMIT = 8


def is_diagnostic_stable_key(stable_key: str) -> bool:
    """True for keys that must not become persistent rule identities."""
    key = str(stable_key or "")
    return not key or key == "unknown" or key.startswith("pid:")


def _normalize_source(source: Any) -> str:
    value = str(source or "unknown")
    return value if value in KNOWN_SOURCES else "unknown"


class DiscoveryStore:
    def __init__(self, path: str | Path | None = None, metadata_path: str | Path | None = None):
        self.path = Path(path) if path else discovery_log_file()
        self.lock_path = self.path.with_suffix(self.path.suffix + ".lock")
        self.metadata_path = (
            Path(metadata_path) if metadata_path else state_path("agent-metadata.json")
        )
        self._thread_lock = threading.Lock()

    # -- event log ---------------------------------------------------------

    def _append(self, record: dict[str, Any]) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with self._thread_lock:
            with self.lock_path.open("a+", encoding="utf-8") as lock:
                fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
                try:
                    with self.path.open("a", encoding="utf-8") as handle:
                        handle.write(
                            json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n"
                        )
                        handle.flush()
                finally:
                    fcntl.flock(lock.fileno(), fcntl.LOCK_UN)

    def observe(
        self,
        identity: AppIdentity,
        *,
        host: str = "",
        policy: str = "inherit",
        descendants: list[int] | None = None,
    ) -> dict[str, Any]:
        now = time.time()
        app_id = application_id(identity)
        source = _normalize_source(identity.source)
        confidence = str(identity.confidence or "unknown")
        if source == "network_extension" and confidence == "authoritative":
            # The extension path provides PID/path metadata only; claiming
            # audit-token authority would be a false statement (ARCH §4).
            confidence = "best_effort"
        record = {
            "ts": now,
            "applicationId": app_id,
            "stableKey": identity.stable_key,
            "name": identity.name,
            "executablePath": identity.executable,
            "bundleId": identity.bundle_id or None,
            "signingIdentifier": identity.signing_identifier or None,
            "pid": identity.pid,
            "processStartTime": identity.process_start_time,
            "scriptPath": identity.script_path or None,
            "launchSessionId": identity.launch_session_id or None,
            "descendants": [int(pid) for pid in (descendants or [])],
            "source": source,
            "confidence": confidence,
            "endpoint": host,
            "policy": policy,
            "nameSeen": identity.name,
        }
        self._append(record)
        return record

    def _events(self) -> list[dict[str, Any]]:
        if not self.path.exists():
            return []
        events: list[dict[str, Any]] = []
        try:
            for line in self.path.read_text(encoding="utf-8").splitlines():
                if not line.strip():
                    continue
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if isinstance(event, dict):
                    events.append(event)
        except OSError:
            return []
        return events

    # -- UI metadata sidecar -------------------------------------------------

    def _read_metadata(self) -> dict[str, dict[str, Any]]:
        data = read_json(self.metadata_path, {}) or {}
        return data if isinstance(data, dict) else {}

    def set_metadata(self, application_id_value: str, patch: dict[str, Any]) -> dict[str, Any]:
        clean = {
            key: patch[key]
            for key in METADATA_FIELDS
            if key in patch and patch[key] is not None
        }
        with self._thread_lock:
            data = self._read_metadata()
            entry = dict(data.get(application_id_value) or {})
            entry.update(clean)
            entry["updatedAt"] = time.time()
            data[application_id_value] = entry
            self.metadata_path.parent.mkdir(parents=True, exist_ok=True)
            atomic_write_json(self.metadata_path, data)
            return entry

    def ignore(self, application_id_value: str, *, ignored: bool = True) -> dict[str, Any]:
        """Set/clear the user's ignored flag (contract §3.3).

        ``ignored=False`` is the explicit un-ignore action: the UI offers it
        and it must actually clear the flag (only ``convert`` used to do so).
        """
        return self.set_metadata(application_id_value, {"ignored": bool(ignored)})

    def convert(
        self,
        application_id_value: str,
        *,
        name: str | None = None,
        kind: str | None = None,
        policy: BypassPolicy | None = None,
    ) -> dict[str, Any] | None:
        """Promote an unknown source into a named agent (contract §3.3).

        The registry keeps the honest attribution evidence; the conversion
        stores the user's chosen display name/kind in the metadata sidecar so
        the application is listed as a real agent from now on.
        """
        if kind is not None and kind not in ("app", "cli", "custom"):
            raise ValueError("kind must be one of app|cli|custom")
        patch: dict[str, Any] = {"ignored": False, "kind": kind or "custom"}
        if name:
            patch["name"] = str(name)[:120]
        self.set_metadata(application_id_value, patch)
        return self.get(application_id_value, policy)

    # -- aggregation ---------------------------------------------------------

    @staticmethod
    def _derive_kind(item: dict[str, Any]) -> str:
        if is_diagnostic_stable_key(str(item.get("stableKey") or "")):
            return "unknown"
        if item.get("bundleId"):
            return "app"
        return "cli"

    def list(self, policy: BypassPolicy | None = None) -> list[dict[str, Any]]:
        apps: dict[str, dict[str, Any]] = {}
        for event in self._events():
            app_id = str(event.get("applicationId") or "")
            if not app_id:
                continue
            item = apps.get(app_id)
            if item is None:
                item = {
                    "applicationId": app_id,
                    "name": event.get("name") or "unknown",
                    "executablePath": event.get("executablePath") or "",
                    "bundleId": event.get("bundleId"),
                    "signingIdentifier": event.get("signingIdentifier"),
                    "pid": event.get("pid"),
                    "processStartTime": event.get("processStartTime"),
                    "scriptPath": event.get("scriptPath"),
                    "launchSessionId": event.get("launchSessionId"),
                    "descendants": list(event.get("descendants") or []),
                    "source": event.get("source") or "unknown",
                    "confidence": event.get("confidence") or "unknown",
                    "endpoints": [],
                    "policy": event.get("policy") or "inherit",
                    "firstSeenAt": event.get("ts"),
                    "lastSeenAt": event.get("ts"),
                    "stableKey": event.get("stableKey") or "",
                    "requestCount": 0,
                    "lastRequestAt": None,
                    "pids": [],
                    "ingressSources": [],
                }
                apps[app_id] = item
            item["pid"] = event.get("pid", item.get("pid"))
            item["processStartTime"] = event.get("processStartTime", item.get("processStartTime"))
            item["launchSessionId"] = event.get("launchSessionId") or item.get("launchSessionId")
            item["source"] = event.get("source") or item.get("source")
            item["confidence"] = event.get("confidence") or item.get("confidence")
            item["lastSeenAt"] = event.get("ts") or item.get("lastSeenAt")
            item["name"] = event.get("name") or item.get("name")
            item["executablePath"] = event.get("executablePath") or item.get("executablePath")
            if event.get("scriptPath"):
                item["scriptPath"] = event["scriptPath"]
            if event.get("descendants"):
                item["descendants"] = list(event["descendants"])
            endpoint = event.get("endpoint")
            if endpoint:
                item["requestCount"] = int(item.get("requestCount") or 0) + 1
                item["lastRequestAt"] = event.get("ts")
                if endpoint not in item["endpoints"]:
                    item["endpoints"].append(endpoint)
            pid = event.get("pid")
            if pid and pid not in item["pids"]:
                item["pids"] = (item["pids"] + [pid])[-_PID_SAMPLE_LIMIT:]
            mode = SOURCE_TO_INGRESS.get(_normalize_source(event.get("source")))
            if mode and mode not in item["ingressSources"]:
                item["ingressSources"].append(mode)

        metadata = self._read_metadata()
        for item in apps.values():
            meta = metadata.get(item["applicationId"]) or {}
            if meta.get("name"):
                item["name"] = meta["name"]
            for flag in ("pinned", "hiddenFromDock", "ignored"):
                item[flag] = bool(meta.get(flag, False))
            item["kind"] = meta.get("kind") or self._derive_kind(item)
            # canonical Agent aliases (contract §1.3; additive over legacy keys)
            item["id"] = item["applicationId"]
            item["path"] = item["executablePath"]
            item["attribution"] = {
                "source": item.get("source") or "unknown",
                "confidence": item.get("confidence") or "unknown",
            }
            runtime = verify_process(item.get("pid"), item.get("processStartTime"))
            item["runtimeState"] = runtime
            item["running"] = runtime == "match"
            if runtime == "reused":
                item["runtimeNote"] = (
                    "pid_reused: the recorded PID now belongs to a different process"
                )
            elif runtime == "unverified" and item.get("pid"):
                item["runtimeNote"] = "process_start_time unknown; liveness not verifiable"
            item["lastUsedAt"] = item.get("lastRequestAt")
            item["endpoint"] = item["endpoints"][-1] if item["endpoints"] else None
            item["bypassAvailable"] = item.get("source") in ("console_launch", "cli_wrapper") and bool(
                item.get("launchSessionId")
            )
            if not item["bypassAvailable"]:
                item["bypassUnavailableReason"] = (
                    "application bypass needs a console-launch/CLI-wrapper session; "
                    "this source cannot exempt a single process from the ingress"
                )
            if policy is not None:
                identity = AppIdentity(
                    name=item.get("name") or "unknown",
                    executable=item.get("executablePath") or "",
                    bundle_id=item.get("bundleId") or "",
                    signing_identifier=item.get("signingIdentifier") or "",
                    pid=item.get("pid"),
                    process_start_time=item.get("processStartTime"),
                    launch_session_id=item.get("launchSessionId") or "",
                    source=item.get("source") or "unknown",
                    confidence=item.get("confidence") or "unknown",
                    script_path=item.get("scriptPath") or "",
                )
                item["policy"] = policy.application_policy(identity)
                item["strategyOverride"] = policy.application_strategy(identity)
            else:
                item["strategyOverride"] = "inherit"
        return sorted(apps.values(), key=lambda item: item.get("lastSeenAt") or 0, reverse=True)

    def unknown_processes(self) -> list[dict[str, Any]]:
        """Sources without a stable identity (contract §3.3 ``UnknownProcess``).

        Unknown stays Unknown: these records are keyed by their diagnostic
        fallback (``pid:`` / ``unknown``) and are never merged into a named
        agent.  The user can convert them into agents or ignore them.
        """
        out: list[dict[str, Any]] = []
        for item in self.list():
            if not is_diagnostic_stable_key(str(item.get("stableKey") or "")):
                continue
            out.append(
                {
                    "id": item["applicationId"],
                    "process": item.get("name") or "unknown",
                    "pid": item.get("pid") or 0,
                    "path": item.get("executablePath") or "",
                    "requests": int(item.get("requestCount") or 0),
                    "hosts": list(item.get("endpoints") or []),
                    "lastSeenAt": item.get("lastSeenAt") or 0,
                    "ignored": bool(item.get("ignored")),
                }
            )
        return out

    def get(self, app_id: str, policy: BypassPolicy | None = None) -> dict[str, Any] | None:
        for item in self.list(policy):
            if item.get("applicationId") == app_id:
                return item
        return None

    def clear(self) -> None:
        try:
            self.path.unlink()
        except FileNotFoundError:
            pass
