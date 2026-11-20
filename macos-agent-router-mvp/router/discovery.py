"""Process discovery records for the control API.

The storage is an append-only JSONL event log; readers aggregate by stable
application key.  It is intentionally simple and crash-safe enough for an MVP,
and never contains prompts, headers, or credentials.
"""

from __future__ import annotations

import fcntl
import hashlib
import json
import threading
import time
from pathlib import Path
from typing import Any

from router.config import discovery_log_file
from router.policy import AppIdentity, BypassPolicy


def application_id(identity: AppIdentity) -> str:
    digest = hashlib.sha1(identity.stable_key.encode("utf-8")).hexdigest()[:16]
    return "app-" + digest


class DiscoveryStore:
    def __init__(self, path: str | Path | None = None):
        self.path = Path(path) if path else discovery_log_file()
        self.lock_path = self.path.with_suffix(self.path.suffix + ".lock")
        self._thread_lock = threading.Lock()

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
    ) -> dict[str, Any]:
        now = time.time()
        app_id = application_id(identity)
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
            "launchSessionId": identity.launch_session_id or None,
            "source": identity.source,
            "confidence": identity.confidence,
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
                    "launchSessionId": event.get("launchSessionId"),
                    "source": event.get("source") or "unknown",
                    "confidence": event.get("confidence") or "unknown",
                    "endpoints": [],
                    "policy": event.get("policy") or "inherit",
                    "firstSeenAt": event.get("ts"),
                    "lastSeenAt": event.get("ts"),
                    "stableKey": event.get("stableKey") or "",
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
            endpoint = event.get("endpoint")
            if endpoint and endpoint not in item["endpoints"]:
                item["endpoints"].append(endpoint)
        if policy is not None:
            for item in apps.values():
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
                )
                item["policy"] = policy.application_policy(identity)
        return sorted(apps.values(), key=lambda item: item.get("lastSeenAt") or 0, reverse=True)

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
