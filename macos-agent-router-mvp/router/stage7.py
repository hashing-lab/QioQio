"""Stage-7 integration surface: runtime event pipeline + the endpoints the
React UI consumes (docs/implementation/00-api-contract.md §3.9/§3.10/§3.11/
§3.12/§3.13).

Everything here is metadata-only and real:

* ``RuntimeEventBus`` — SSE-backed event ring (contract §1.12 envelope,
  §3.12 ``event: runtime`` frames, ``Last-Event-ID`` replay, 15s heartbeat).
* ``RequestStore`` — canonical RequestLog views built from the mock gateway's
  metadata-only JSONL log (never bodies/credentials; store.py allowlist).
* ``DiagnosticStore`` — DiagnosticEvent ring fed by real observables.
* ``GatewayLogWatcher`` / ``HealthWatcher`` — background threads that publish
  observed events (request.completed, route.selected, health.changed,
  recovery.phase / proxy.external_change, agent.seen).
* ``SettingsStore`` — persisted UI settings (0600, atomic write).
* ``ingress_states`` / ``model_catalog`` — computed views with persisted intent.

Times exposed over the API are unix **milliseconds** (UI convention); internal
records keep the backend's unix-seconds convention and are converted at the
mapping boundary.  Nothing here fabricates observations: a value that was not
observed is omitted or zero, never invented.
"""

from __future__ import annotations

import json
import os
import queue
import threading
import time
import uuid
from collections import deque
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable
from urllib.parse import urlsplit

from router.config import app_support_dir, atomic_write_json, read_json
from router.health import check_network
from router.shim import shim_status

CONTRACT_VERSION = 1


def ms(value: float | int | None) -> int:
    """Public unix-seconds → unix-ms converter (used by control.py too)."""
    return _ms(value)


def _ms(value: float | int | None) -> int:
    """Unix seconds (backend convention) → unix ms (API convention)."""
    if value is None:
        return 0
    return int(float(value) * 1000)


def _iso_now() -> str:
    return datetime.now(timezone.utc).isoformat()


# ---------------------------------------------------------------------------
# Runtime event bus (contract §1.12 / §3.12)
# ---------------------------------------------------------------------------


class RuntimeEventBus:
    """Ring buffer + subscriber queues for RuntimeEvent envelopes.

    Event ids are monotonic ``evt-<n>`` so ``Last-Event-ID`` replay is a
    numeric resume.  Subscribers get a bounded queue; a slow consumer drops
    the oldest events rather than blocking publishers (and re-syncs via the
    REST refresh the UI already performs).
    """

    def __init__(self, maxlen: int = 1000, subscriber_maxlen: int = 400):
        self._lock = threading.Lock()
        self._cond = threading.Condition(self._lock)
        self._seq = 0
        self._ring: deque[dict[str, Any]] = deque(maxlen=maxlen)
        self._subscribers: list[queue.Queue[dict[str, Any]]] = []
        self._subscriber_maxlen = subscriber_maxlen

    def publish(
        self,
        event_type: str,
        source: str,
        *,
        scope: str = "system",
        observation: str = "observed",
        confidence: str | None = None,
        launch_session_id: str | None = None,
        request_id: str | None = None,
        agent_id: str | None = None,
        evidence: list[dict[str, str]] | None = None,
        payload: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        event = {
            "id": "",
            "at": _ms(time.time()),
            "type": event_type,
            "source": source,
            "launchSessionId": launch_session_id or None,
            "requestId": request_id or None,
            "agentId": agent_id or None,
            "evidence": evidence or None,
            "observation": observation,
            "confidence": confidence,
            "scope": scope,
            "payload": payload or None,
        }
        return self.publish_raw(event)

    def publish_raw(self, event: dict[str, Any]) -> dict[str, Any]:
        """Adopt an externally produced envelope (e.g. the launch monitor)."""
        with self._cond:
            self._seq += 1
            event = dict(event)
            event["id"] = f"evt-{self._seq}"
            self._ring.append(event)
            for q in self._subscribers:
                if q.full():
                    try:
                        q.get_nowait()
                    except queue.Empty:
                        pass
                q.put(event)
            self._cond.notify_all()
        return event

    def subscribe(self) -> "queue.Queue[dict[str, Any]]":
        q: "queue.Queue[dict[str, Any]]" = queue.Queue(maxsize=self._subscriber_maxlen)
        with self._lock:
            self._subscribers.append(q)
        return q

    def unsubscribe(self, q: "queue.Queue[dict[str, Any]]") -> None:
        with self._lock:
            try:
                self._subscribers.remove(q)
            except ValueError:
                pass

    def replay_after(self, last_event_id: str | None) -> list[dict[str, Any]]:
        """Events strictly after ``last_event_id`` (contract §3.12 续传)."""
        if not last_event_id:
            return []
        try:
            seq = int(str(last_event_id).removeprefix("evt-"))
        except ValueError:
            return []
        with self._lock:
            return [event for event in self._ring if _event_seq(event["id"]) > seq]

    def snapshot(self, limit: int = 100) -> list[dict[str, Any]]:
        with self._lock:
            return list(self._ring)[-max(1, int(limit)):]


def _event_seq(event_id: str) -> int:
    try:
        return int(str(event_id).removeprefix("evt-"))
    except ValueError:
        return 0


def sse_frame(event: dict[str, Any]) -> str:
    """One ``event: runtime`` frame (contract §3.12)."""
    data = json.dumps(event, ensure_ascii=False, separators=(",", ":"))
    return f"id: {event.get('id', '')}\nevent: runtime\ndata: {data}\n\n"


# ---------------------------------------------------------------------------
# Requests (contract §3.9) — canonical views over the gateway metadata log
# ---------------------------------------------------------------------------


class RequestStore:
    """In-memory RequestLog index built only from observed gateway records."""

    def __init__(self, maxlen: int = 2000):
        self._lock = threading.Lock()
        self._order: deque[str] = deque(maxlen=maxlen)
        self._by_id: dict[str, dict[str, Any]] = {}

    def upsert(self, log: dict[str, Any]) -> bool:
        """Insert a request log; returns False for an already-seen id."""
        with self._lock:
            rid = str(log.get("id") or "")
            if not rid or rid in self._by_id:
                return False
            self._by_id[rid] = log
            self._order.append(rid)
            return True

    def merge(self, log: dict[str, Any]) -> bool:
        """Insert-or-patch one request log by id (frontend tunnel records).

        A tunneled connection is observed twice in frontend.jsonl — once at
        the pre-TLS decision and once at ``connection.closed`` — so the second
        record must enrich the first (bytes/duration) instead of being
        dropped.  Returns True when a new row was created.
        """
        with self._lock:
            rid = str(log.get("id") or "")
            if not rid:
                return False
            existing = self._by_id.get(rid)
            if existing is None:
                self._by_id[rid] = log
                self._order.append(rid)
                return True
            for key, value in log.items():
                if value is None:
                    continue
                existing[key] = value
            return False

    def get(self, request_id: str) -> dict[str, Any] | None:
        with self._lock:
            return self._by_id.get(request_id)

    def query(
        self,
        *,
        limit: int = 200,
        since_id: str | None = None,
        agent_id: str | None = None,
        endpoint_id: str | None = None,
        status: str | None = None,
        modified_only: bool | None = None,
        q: str | None = None,
    ) -> dict[str, Any]:
        """Newest-first page; ``nextSinceId`` resumes after the last returned id."""
        with self._lock:
            items = [self._by_id[rid] for rid in self._order if rid in self._by_id]
        ordered = sorted(items, key=lambda item: int(item.get("ts") or 0), reverse=True)
        if since_id:
            seq = [i for i, item in enumerate(ordered) if item["id"] == since_id]
            if seq:
                ordered = ordered[seq[0] + 1:]
        if agent_id:
            ordered = [item for item in ordered if item.get("agentId") == agent_id]
        if endpoint_id:
            ordered = [item for item in ordered if item.get("endpointId") == endpoint_id]
        if status:
            ordered = [item for item in ordered if item.get("status") == status]
        if modified_only:
            ordered = [item for item in ordered if item.get("requestModified")]
        needle = (q or "").strip().lower()
        if needle:
            def _match(item: dict[str, Any]) -> bool:
                haystack = " ".join(
                    str(item.get(key) or "")
                    for key in ("host", "path", "agentLabel", "originalModel", "actualModel", "provider")
                ).lower()
                return needle in haystack

            ordered = [item for item in ordered if _match(item)]
        limit = max(1, min(int(limit or 200), 1000))
        page = ordered[:limit]
        next_since = page[-1]["id"] if len(ordered) > limit and page else None
        return {"requests": page, "nextSinceId": next_since}

    def find_by_any_id(self, value: str) -> dict[str, Any] | None:
        with self._lock:
            return self._by_id.get(value)

    def usage(
        self,
        *,
        group_by: str = "agent",
        from_ms: int | None = None,
        to_ms: int | None = None,
    ) -> dict[str, Any]:
        """Server-side aggregation (contract §3.9 GET /api/usage).

        Buckets carry only what the metadata log observed.  ``costEstimate``
        is omitted entirely — the MVP has no price table, so estimating one
        here would fabricate a number (ARCH §10).
        """
        key_field = {
            "agent": "agentId",
            "endpoint": "endpointId",
            "provider": "provider",
            "model": "actualModel",
        }.get(group_by, "agentId")
        with self._lock:
            items = [self._by_id[rid] for rid in self._order if rid in self._by_id]
        buckets: dict[str, dict[str, Any]] = {}
        for item in items:
            ts = int(item.get("ts") or 0)
            if from_ms is not None and ts < from_ms:
                continue
            if to_ms is not None and ts > to_ms:
                continue
            raw_key = item.get(key_field)
            key = str(raw_key) if raw_key else "unknown"
            bucket = buckets.setdefault(
                key,
                {"key": key, "tokensIn": 0, "tokensOut": 0, "cached": 0, "requests": 0, "errors": 0},
            )
            usage = item.get("usage") or {}
            bucket["tokensIn"] += int(usage.get("tokensIn") or 0)
            bucket["tokensOut"] += int(usage.get("tokensOut") or 0)
            bucket["cached"] += int(usage.get("cached") or 0)
            bucket["requests"] += 1
            if item.get("status") == "error":
                bucket["errors"] += 1
        ordered = sorted(buckets.values(), key=lambda row: row["requests"], reverse=True)
        return {"buckets": ordered, "groupBy": group_by}


def request_log_from_record(
    record: dict[str, Any],
    *,
    resolve_agent: Callable[[dict[str, Any]], tuple[str | None, str]] | None = None,
) -> dict[str, Any]:
    """Gateway metadata record → canonical RequestLog (contract §1.10).

    The gateway log is metadata-only by construction (gateway/store.py
    ALLOWED_KEYS): no bodies, headers or credentials exist to leak here.
    """
    error = str(record.get("error") or "") or None
    code = record.get("status")
    status_value = int(code) if isinstance(code, (int, float)) else 0
    if error:
        status = "error"
    elif 200 <= status_value < 400:
        status = "ok"
    else:
        status = "error"
    started = float(record.get("ts") or 0.0)
    duration_ms = record.get("duration_ms")
    strategy = str(record.get("strategy") or record.get("decision") or "")
    if not strategy:
        # Honest derivation from the recorded route_mode (the gateway now
        # records "keep" for direct no-header calls instead of the old
        # blanket "heuristic"): a rule-selected model is "route", everything
        # else kept the original model.  The previous unconditional "keep"
        # default mislabeled non-canonical probes as canonical decisions.
        strategy = "route" if str(record.get("route_mode") or "") == "rule" else "keep"
    agent_id: str | None = None
    agent_label = str(record.get("application") or record.get("process") or "").strip()
    if resolve_agent is not None:
        agent_id, agent_label = resolve_agent(record)
    if not agent_label:
        agent_label = "unknown"
    log: dict[str, Any] = {
        "id": str(record.get("request_id") or uuid.uuid4().hex),
        "ts": _ms(started),
        "endAt": _ms(started + float(duration_ms) / 1000.0) if duration_ms is not None else None,
        "agentId": agent_id,
        "agentLabel": agent_label,
        "launchSessionId": str(record.get("launch_session_id") or "") or None,
        "endpointId": str(record.get("endpoint_id") or "") or None,
        "host": str(record.get("host") or ""),
        "path": str(record.get("path") or ""),
        "method": str(record.get("method") or "") or None,
        "originalModel": str(record.get("original_model") or "") or None,
        "actualModel": str(record.get("routed_model") or "") or None,
        "provider": str(record.get("provider") or ""),
        "strategy": strategy,
        "ruleId": str(record.get("selected_rule_id") or "") or None,
        "trace": [],
        "status": status,
        "code": status_value or None,
        "latency": float(duration_ms) if duration_ms is not None else None,
        "ttft": float(record["ttft_ms"]) if record.get("ttft_ms") is not None else None,
        "usage": {
            "tokensIn": int(record.get("tokens_in") or 0),
            "tokensOut": int(record.get("tokens_out") or 0),
            "cached": int(record.get("tokens_cached") or 0),
            "quality": str(record.get("usage_quality") or "estimated"),
            "method": str(record.get("usage_method") or "") or None,
        },
        "bytes": int(record.get("bytes_sent") or 0) or None,
        "error": error,
        "fallback": (
            {
                "from": str(record.get("original_model") or ""),
                "to": str(record.get("fallback_provider") or ""),
                "reason": str(record.get("fallback_reason") or ""),
            }
            if record.get("fallback_provider")
            else None
        ),
        "requestModified": bool(record.get("request_modified")),
    }
    return {key: value for key, value in log.items() if value is not None}


# ---------------------------------------------------------------------------
# Diagnostics ring (contract §3.10 GET /api/diagnostics/events)
# ---------------------------------------------------------------------------


class DiagnosticStore:
    def __init__(self, maxlen: int = 500):
        self._lock = threading.Lock()
        self._seq = 0
        self._ring: deque[dict[str, Any]] = deque(maxlen=maxlen)

    def add(
        self,
        *,
        level: str,
        kind: str,
        title: str,
        detail: str | None = None,
        component: str | None = None,
        at: float | None = None,
    ) -> dict[str, Any]:
        with self._lock:
            self._seq += 1
            event = {
                "id": f"diag-{self._seq}",
                "at": _ms(at if at is not None else time.time()),
                "level": level,
                "kind": kind,
                "title": title,
                "detail": detail,
                "component": component,
            }
            self._ring.appendleft(event)
            return event

    def query(self, *, limit: int = 100, level: str | None = None) -> list[dict[str, Any]]:
        with self._lock:
            items = list(self._ring)
        if level:
            items = [item for item in items if item.get("level") == level]
        return items[: max(1, min(int(limit or 100), 500))]

    def seed_from_journal(self, journal: dict[str, Any] | None, journal_path: str) -> None:
        phase = str((journal or {}).get("phase") or "")
        if not phase:
            return
        level = {"external_change": "warn", "failed": "error"}.get(phase, "info")
        self.add(
            level=level,
            kind="incident",
            title=f"恢复日志阶段：{phase}",
            detail=journal_path,
            component="systemProxy",
            at=(journal or {}).get("updatedAt"),
        )


# ---------------------------------------------------------------------------
# Background watchers — publish only what was actually observed
# ---------------------------------------------------------------------------


class GatewayLogWatcher(threading.Thread):
    """Tail the gateway metadata JSONL; publish request/route/agent events.

    Also feeds ``RequestStore`` and ``DiagnosticStore``.  File rotation is
    handled by tracking (inode, size): a smaller inode or size resets the
    offset.
    """

    def __init__(
        self,
        *,
        path: Path,
        bus: RuntimeEventBus,
        requests: RequestStore,
        diagnostics: DiagnosticStore,
        resolve_agent: Callable[[dict[str, Any]], tuple[str | None, str]] | None = None,
        discovery_path: Path | None = None,
        poll_seconds: float = 1.0,
    ):
        super().__init__(daemon=True, name="stage7-gateway-log-watcher")
        self.path = Path(path)
        self.bus = bus
        self.requests = requests
        self.diagnostics = diagnostics
        self.resolve_agent = resolve_agent
        self.discovery_path = Path(discovery_path) if discovery_path else None
        self.poll_seconds = poll_seconds
        self._stop = threading.Event()
        self._offset = 0
        self._inode: int | None = None
        self._discovery_seen: set[str] = set()

    def stop(self) -> None:
        self._stop.set()

    def _read_lines(self) -> list[str]:
        if not self.path.exists():
            return []
        try:
            stat = self.path.stat()
        except OSError:
            return []
        if self._inode is not None and (stat.st_ino != self._inode or stat.st_size < self._offset):
            self._offset = 0  # rotated/truncated: start over, ids dedupe replays
        self._inode = stat.st_ino
        if stat.st_size <= self._offset:
            return []
        lines: list[str] = []
        try:
            with self.path.open("r", encoding="utf-8") as handle:
                handle.seek(self._offset)
                chunk = handle.read()
                self._offset = handle.tell()
        except OSError:
            return []
        for line in chunk.splitlines():
            line = line.strip()
            if line:
                lines.append(line)
        return lines

    def _poll_discovery(self) -> None:
        """New applicationIds in the discovery log → agent.seen (observed)."""
        if self.discovery_path is None or not self.discovery_path.exists():
            return
        try:
            text = self.discovery_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return
        for line in text.splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError:
                continue
            app_id = str(record.get("applicationId") or "")
            if not app_id or app_id in self._discovery_seen:
                continue
            self._discovery_seen.add(app_id)
            self.bus.publish(
                "agent.seen",
                "control",
                scope="session",
                agent_id=app_id,
                confidence=str(record.get("confidence") or "") or None,
                evidence=[
                    {"kind": "discovery_log", "ref": f"{self.discovery_path.name}:{app_id}"}
                ]
                if self.discovery_path is not None
                else None,
                payload={
                    "stableKey": record.get("stableKey"),
                    "name": record.get("name"),
                    "source": record.get("source"),
                },
            )

    def run(self) -> None:
        # Seed seen-ids from existing files so a restart does not replay old
        # traffic as new events (replay after restart is the ring's job).
        self._poll_discovery()
        for line in self._read_lines():
            try:
                record = json.loads(line)
            except json.JSONDecodeError:
                continue
            log = request_log_from_record(record, resolve_agent=self.resolve_agent)
            self.requests.upsert(log)
        while not self._stop.is_set():
            self._poll_discovery()
            for line in self._read_lines():
                try:
                    record = json.loads(line)
                except json.JSONDecodeError:
                    continue
                self._handle_record(record)
            self._stop.wait(self.poll_seconds)

    def _handle_record(self, record: dict[str, Any]) -> None:
        if str(record.get("event") or "") != "request":
            return
        log = request_log_from_record(record, resolve_agent=self.resolve_agent)
        fresh = self.requests.upsert(log)
        if not fresh:
            return
        if record.get("error"):
            self.diagnostics.add(
                level="warn",
                kind="incident",
                title=f"请求失败：{log.get('host')}{log.get('path') or ''}",
                detail=str(record.get("error"))[:300],
                component="gateway",
                at=record.get("ts"),
            )
        self.bus.publish(
            "request.completed",
            "gateway",
            scope="request",
            request_id=log["id"],
            agent_id=log.get("agentId"),
            launch_session_id=log.get("launchSessionId"),
            confidence=str(record.get("application_confidence") or "") or None,
            evidence=[{"kind": "gateway_log", "ref": f"{self.path.name}:{log['id']}"}],
            payload={
                "requestId": log["id"],
                "agentId": log.get("agentId"),
                "agentLabel": log.get("agentLabel"),
                "host": log.get("host"),
                "path": log.get("path"),
                "ruleId": log.get("ruleId"),
                "ruleName": None,
                "status": log.get("status"),
                "code": log.get("code"),
                "latencyMs": log.get("latency"),
                "originalModel": log.get("originalModel"),
                "actualModel": log.get("actualModel"),
                "provider": log.get("provider"),
            },
        )
        # route.selected: only when the data plane actually recorded a rule.
        rule_id = log.get("ruleId")
        if rule_id:
            self.bus.publish(
                "route.selected",
                "gateway",
                scope="request",
                request_id=log["id"],
                agent_id=log.get("agentId"),
                launch_session_id=log.get("launchSessionId"),
                confidence=str(record.get("application_confidence") or "") or None,
                observation="observed",
                payload={
                    "requestId": log["id"],
                    "ruleId": rule_id,
                    "strategy": log.get("strategy"),
                    "decision": str(record.get("decision") or ""),
                    "endpointId": log.get("endpointId"),
                    "originalModel": log.get("originalModel"),
                    "actualModel": log.get("actualModel"),
                    "provider": log.get("provider"),
                },
            )


class FrontendLogWatcher(threading.Thread):
    """Tail the frontend JSONL and surface tunneled connections (contract §1.10).

    The gateway log only ever sees requests the data plane decided to parse.
    pre-TLS passthrough/bypass CONNECTs stop at the frontend: their ``decision``
    and ``connection.closed`` records land in frontend.jsonl.  This watcher
    pairs the two records (by connection_id) into one canonical RequestLog row
    with ``strategy="passthrough"`` and ``status="tunnel"`` so the UI's
    透传/tunnel views show real connections instead of dead branches.
    """

    def __init__(
        self,
        *,
        path: Path,
        requests: RequestStore,
        resolve_agent: Callable[[dict[str, Any]], tuple[str | None, str]] | None = None,
        poll_seconds: float = 1.0,
    ):
        super().__init__(daemon=True, name="stage7-frontend-log-watcher")
        self.path = Path(path)
        self.requests = requests
        self.resolve_agent = resolve_agent
        self.poll_seconds = poll_seconds
        self._stop = threading.Event()
        self._offset = 0
        self._inode: int | None = None
        self._open_tunnels: dict[str, dict[str, Any]] = {}

    def stop(self) -> None:
        self._stop.set()

    def _read_records(self) -> list[dict[str, Any]]:
        if not self.path.exists():
            return []
        try:
            stat = self.path.stat()
        except OSError:
            return []
        if self._inode is not None and (stat.st_ino != self._inode or stat.st_size < self._offset):
            self._offset = 0
            self._open_tunnels.clear()
        self._inode = stat.st_ino
        if stat.st_size <= self._offset:
            return []
        records: list[dict[str, Any]] = []
        try:
            with self.path.open("r", encoding="utf-8") as handle:
                handle.seek(self._offset)
                chunk = handle.read()
                self._offset = handle.tell()
        except OSError:
            return []
        for line in chunk.splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(record, dict):
                records.append(record)
        return records

    def _tunnel_log(self, record: dict[str, Any]) -> dict[str, Any]:
        started = float(record.get("ts") or 0.0)
        agent_id: str | None = None
        agent_label = str(record.get("app") or "").strip()
        if self.resolve_agent is not None:
            agent_id, agent_label = self.resolve_agent(record)
        if not agent_label:
            agent_label = "unknown"
        connection_id = str(record.get("connection_id") or uuid.uuid4().hex)
        return {
            "id": f"tunnel-{connection_id}",
            "ts": _ms(started),
            "endAt": None,
            "agentId": agent_id,
            "agentLabel": agent_label,
            "launchSessionId": str(record.get("launch_session_id") or "") or None,
            "endpointId": str(record.get("endpoint_id") or "") or None,
            "host": str(record.get("host") or ""),
            "path": "",
            "method": "CONNECT",
            "originalModel": None,
            "actualModel": None,
            "provider": "",
            "strategy": "passthrough",
            "ruleId": None,
            "trace": [],
            "status": "tunnel",
            "latency": None,
            "usage": {
                "tokensIn": 0,
                "tokensOut": 0,
                "cached": 0,
                "quality": "estimated",
            },
            "bytes": None,
            "fallback": None,
            "requestModified": False,
        }
        # Canonical rows never carry None-valued keys (same shape as
        # request_log_from_record output).
        return {key: value for key, value in log.items() if value is not None}

    def _handle_record(self, record: dict[str, Any]) -> None:
        event = str(record.get("event") or "")
        connection_id = str(record.get("connection_id") or "")
        if event == "decision" and str(record.get("decision") or "") != "to_gateway":
            # pre-TLS passthrough/bypass CONNECT: the TLS session is never
            # terminated, so no model/path/usage exists — only metadata.
            log = self._tunnel_log(record)
            self._open_tunnels[connection_id] = log
            self.requests.merge(log)
            return
        if event == "connection.closed" and connection_id in self._open_tunnels:
            log = self._open_tunnels.pop(connection_id)
            ended = float(record.get("ts") or 0.0)
            started = float(log.get("ts") or 0.0) / 1000.0
            log["endAt"] = _ms(ended) if ended else None
            log["latency"] = max(0.0, ended - started) * 1000.0 if ended else None
            log["bytes"] = int(record.get("bytes_to_upstream") or 0) + int(
                record.get("bytes_to_client") or 0
            )
            log["error"] = (
                str(record.get("reason")) if record.get("reason") not in ("done", None) else None
            )
            self.requests.merge(log)

    def run(self) -> None:
        for record in self._read_records():
            self._handle_record(record)
        while not self._stop.is_set():
            for record in self._read_records():
                self._handle_record(record)
            self._stop.wait(self.poll_seconds)


class HealthWatcher(threading.Thread):
    """Observe network health + recovery journal phase transitions.

    * ``health.changed`` — upstream/internet state flips (real probes via
      ``router.health.check_network``, the same probe ``/api/status`` uses).
    * ``recovery.phase`` / ``proxy.external_change`` — the recovery journal on
      disk changes phase (the supervisor/watchdog is the writer; this watcher
      only reads).
    """

    def __init__(
        self,
        *,
        bus: RuntimeEventBus,
        diagnostics: DiagnosticStore,
        journal_path: Path,
        upstream_provider: Callable[[], str],
        interval_seconds: float = 10.0,
        network_seconds: float = 15.0,
    ):
        super().__init__(daemon=True, name="stage7-health-watcher")
        self.bus = bus
        self.diagnostics = diagnostics
        self.journal_path = Path(journal_path)
        self.upstream_provider = upstream_provider
        self.interval_seconds = interval_seconds
        self.network_seconds = network_seconds
        self._stop = threading.Event()
        self._last_phase: str | None = None
        self._last_health: dict[str, str] | None = None
        self._last_network_at = 0.0

    def stop(self) -> None:
        self._stop.set()

    def _check_journal(self) -> None:
        payload = read_json(self.journal_path, None)
        phase = str((payload or {}).get("phase") or "")
        if not phase:
            return
        if self._last_phase is None:
            self._last_phase = phase
            return
        if phase != self._last_phase:
            self._last_phase = phase
            self.bus.publish(
                "recovery.phase",
                "control",
                scope="system",
                payload={"phase": phase, "journalPath": str(self.journal_path)},
            )
            self.diagnostics.add(
                level="info" if phase not in ("external_change", "failed") else "warn",
                kind="incident",
                title=f"恢复日志阶段：{phase}",
                detail=str(self.journal_path),
                component="systemProxy",
            )
            if phase == "external_change":
                self.bus.publish(
                    "proxy.external_change",
                    "control",
                    scope="system",
                    payload={"journalPath": str(self.journal_path)},
                )

    def _check_network(self) -> None:
        upstream = self.upstream_provider() or ""
        try:
            network = check_network(upstream=upstream, timeout=3.0)
        except OSError:
            return
        states = {
            "upstream": "ok" if (network.get("upstream_reachable") or (not upstream and network.get("direct_reachable"))) else "down",
            "internet": "ok" if network.get("internet_reachable") else "down",
        }
        if self._last_health is None:
            self._last_health = states
            return
        if states != self._last_health:
            before = self._last_health
            self._last_health = states
            self.bus.publish(
                "health.changed",
                "control",
                scope="system",
                payload={
                    "component": "upstream" if states["upstream"] != before["upstream"] else "internet",
                    "before": before,
                    "after": states,
                    "upstreamUrl": upstream or None,
                },
            )
            degraded = states["internet"] == "down" or states["upstream"] == "down"
            detail = (
                f"upstream {before['upstream']}→{states['upstream']}, "
                f"internet {before['internet']}→{states['internet']}"
            )
            self.diagnostics.add(
                level="warn" if degraded else "ok",
                kind="incident" if degraded else "repair",
                title=f"网络健康状态变化：{detail}",
                detail=detail,
                component="internet" if states["internet"] != before["internet"] else "upstream",
            )

    def run(self) -> None:
        while not self._stop.is_set():
            self._check_journal()
            if time.time() - self._last_network_at >= self.network_seconds:
                self._last_network_at = time.time()
                self._check_network()
            self._stop.wait(self.interval_seconds)


# ---------------------------------------------------------------------------
# Settings (contract §3.11) — persisted UI preferences (0600)
# ---------------------------------------------------------------------------

SETTINGS_FILE = "settings.json"

SETTINGS_DEFAULTS: dict[str, Any] = {
    "closeBehavior": "hide",
    "appearance": "system",
    "menubarIcon": True,
    "storeBodies": False,
    "logRetention": 7,
    "redact": True,
    "timeout": 120,
    "retries": 1,
    "concurrency": 16,
    "telemetry": False,
    "httpsInspection": True,
}

SETTINGS_FIELDS = tuple(SETTINGS_DEFAULTS)

_INGRESS_MODES = ("system_proxy", "cli_wrapper", "console_launch", "network_extension")


def _settings_file() -> Path:
    return app_support_dir() / SETTINGS_FILE


class SettingsStore:
    """UI settings; ``launchAtLogin`` lives in config.json (system intent)."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._intent: dict[str, bool] = {}

    def load(self) -> dict[str, Any]:
        data = read_json(_settings_file(), None)
        if not isinstance(data, dict):
            data = {}
        stored = {key: data[key] for key in SETTINGS_FIELDS if key in data}
        intent = data.get("ingressIntent")
        self._intent = {mode: bool(intent.get(mode)) for mode in _INGRESS_MODES} if isinstance(intent, dict) else {}
        merged = {**SETTINGS_DEFAULTS, **stored}
        return merged

    def patch(self, patch: dict[str, Any]) -> dict[str, Any]:
        merged = self.load()
        unknown = sorted(set(patch) - set(SETTINGS_FIELDS))
        if unknown:
            raise ValueError(f"unknown settings fields: {unknown}")
        if "closeBehavior" in patch and patch["closeBehavior"] not in ("hide", "quit"):
            raise ValueError("closeBehavior must be hide|quit")
        if "appearance" in patch and patch["appearance"] not in ("system", "light", "dark"):
            raise ValueError("appearance must be system|light|dark")
        for key in ("logRetention", "timeout", "retries", "concurrency"):
            if key in patch:
                if not isinstance(patch[key], int) or patch[key] < 0:
                    raise ValueError(f"{key} must be a non-negative integer")
        merged.update({key: patch[key] for key in SETTINGS_FIELDS if key in patch})
        self.save(merged)
        return merged

    def save(self, merged: dict[str, Any]) -> None:
        payload = {key: merged[key] for key in SETTINGS_FIELDS}
        payload["ingressIntent"] = dict(self._intent)
        _settings_file().parent.mkdir(parents=True, exist_ok=True)
        atomic_write_json(_settings_file(), payload, mode=0o600)

    # -- ingress intent (contract §1.2 / §3.2 PATCH /api/ingress/{mode}) ----

    def ingress_intent(self, mode: str) -> bool:
        return bool(self._intent.get(mode))

    def set_ingress_intent(self, mode: str, enabled: bool) -> None:
        if mode not in _INGRESS_MODES:
            raise ValueError(f"unknown ingress mode: {mode}")
        self.load()  # hydrate self._intent from disk first
        self._intent[mode] = bool(enabled)
        merged = {**SETTINGS_DEFAULTS}
        stored = read_json(_settings_file(), None)
        if isinstance(stored, dict):
            merged.update({key: stored[key] for key in SETTINGS_FIELDS if key in stored})
        self.save(merged)


def ingress_states(
    store: SettingsStore,
    *,
    phase: str,
    system_proxy_ok: bool,
    console_launch_running: bool,
) -> list[dict[str, Any]]:
    """Computed IngressState[] — intent from settings, active from runtime."""
    shims = []
    try:
        shims = shim_status()
    except OSError:
        shims = []
    # Contract §1.2: active = "runtime actually in effect".  A shim *file*
    # existing on disk is NOT effect — only a PATH that resolves the command
    # to the shim (shadowing) actually routes CLI agents through QioQio.
    cli_installed = any(row.get("installed") for row in shims)
    cli_active = any(row.get("shadowing") for row in shims)
    proxy_applied = phase in ("applied", "active") and system_proxy_ok
    return [
        {
            "mode": "system_proxy",
            "enabled": store.ingress_intent("system_proxy"),
            "active": proxy_applied,
            **(
                {"detail": "系统代理尚未接管（接入开关已打开，等待接管生效）"}
                if store.ingress_intent("system_proxy") and not proxy_applied
                else {}
            ),
        },
        {
            "mode": "cli_wrapper",
            "enabled": store.ingress_intent("cli_wrapper"),
            "active": cli_active,
            **(
                {}
                if cli_active
                else {
                    "detail": (
                        "shim 已安装，但本进程 PATH 尚未解析到它（命令未接管；"
                        "PATH block 需在用户 shell 生效）"
                        if cli_installed
                        else "未安装 CLI shim（qioqio shim install）"
                    )
                }
            ),
        },
        {
            "mode": "console_launch",
            "enabled": store.ingress_intent("console_launch"),
            "active": console_launch_running,
        },
        {
            "mode": "network_extension",
            "enabled": False,
            "active": False,
            "detail": "本轮未实现（只读展示）",
        },
    ]


# ---------------------------------------------------------------------------
# Model catalog (contract §3.8 /api/models/catalog)
# ---------------------------------------------------------------------------

CATALOG_FILE = "model-catalog.json"


def _catalog_file() -> Path:
    return app_support_dir() / CATALOG_FILE


def load_model_catalog(default_provider: str, allowed_models: list[str]) -> list[dict[str, Any]]:
    """Catalog rows; first run seeds honestly from allowed_models (no fake
    labels/contexts — unknown values stay empty strings)."""
    data = read_json(_catalog_file(), None)
    rows = data.get("models") if isinstance(data, dict) else None
    if not isinstance(rows, list):
        rows = [
            {
                "id": model,
                "label": model,
                "alias": None,
                "context": "",
                "providers": [default_provider],
                "enabled": True,
            }
            for model in allowed_models
        ]
    return rows


def save_model_catalog(models: list[dict[str, Any]]) -> None:
    _catalog_file().parent.mkdir(parents=True, exist_ok=True)
    atomic_write_json(_catalog_file(), {"version": 1, "models": models}, mode=0o600)


def patch_model_catalog(
    patch_models: list[dict[str, Any]],
    *,
    default_provider: str,
    allowed_models: list[str],
) -> tuple[list[dict[str, Any]], list[str]]:
    """Merge a catalog patch; returns (rows, new_allowed_models)."""
    rows = load_model_catalog(default_provider, allowed_models)
    by_id = {str(row.get("id")): row for row in rows if row.get("id")}
    for raw in patch_models:
        model_id = str(raw.get("id") or "").strip()
        if not model_id:
            raise ValueError("catalog model needs an id")
        row = by_id.get(model_id) or {
            "id": model_id,
            "label": model_id,
            "alias": None,
            "context": "",
            "providers": [default_provider],
            "enabled": False,
        }
        if "label" in raw:
            row["label"] = str(raw["label"])[:120]
        if "alias" in raw:
            row["alias"] = str(raw["alias"])[:120] if raw["alias"] else None
        if "context" in raw:
            row["context"] = str(raw["context"])[:60]
        if "providers" in raw and isinstance(raw["providers"], list):
            row["providers"] = [str(item) for item in raw["providers"]]
        if "enabled" in raw:
            row["enabled"] = bool(raw["enabled"])
        by_id[model_id] = row
    merged = list(by_id.values())
    save_model_catalog(merged)
    allowed = [row["id"] for row in merged if row.get("enabled")]
    return merged, allowed


# ---------------------------------------------------------------------------
# Small shared helpers used by the control endpoints
# ---------------------------------------------------------------------------


def conflict_ports(ports: dict[str, int], *, skip_free: bool = False) -> list[dict[str, Any]]:
    """Live §1-table occupancy: [{port, error}] for ports not free."""
    import socket

    occupied: list[dict[str, Any]] = []
    for name, port in sorted(ports.items()):
        sock = socket.socket()
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            sock.bind(("127.0.0.1", int(port)))
        except OSError:
            occupied.append({"port": int(port), "holder": name})
        finally:
            sock.close()
    return occupied


def resolve_agent_from_discovery(
    discovery_list: Callable[[], list[dict[str, Any]]],
) -> Callable[[dict[str, Any]], tuple[str | None, str]]:
    """Build the gateway-record → (agentId, label) resolver.

    Match priority: launchSessionId (authoritative) → pid → process name.
    Nothing is inferred beyond the recorded identity fields.
    """

    def resolve(record: dict[str, Any]) -> tuple[str | None, str]:
        try:
            apps = discovery_list()
        except Exception:  # noqa: BLE001 - attribution is best-effort
            apps = []
        launch_session = str(record.get("launch_session_id") or "")
        pid = record.get("pid")
        name = str(record.get("application") or record.get("process") or "").strip()
        by_session = by_pid = by_name = None
        for app in apps:
            if launch_session and str(app.get("launchSessionId") or "") == launch_session:
                by_session = app
                break
            if pid and not by_pid and pid in (app.get("pids") or []):
                by_pid = app
            if name and not by_name and str(app.get("name") or "") == name:
                by_name = app
        app = by_session or by_pid or by_name
        if app is None:
            return None, name or "unknown"
        label = str(app.get("name") or name or "unknown")
        return str(app.get("id")), label

    return resolve


def gateway_probe(gateway_port: int, model: str = "mock-fast") -> dict[str, Any]:
    """Real end-to-end probe against the LOCAL mock gateway (loopback).

    Never touches a real provider: the mock gateway is the MVP data plane.
    """
    import urllib.error
    import urllib.request

    url = f"http://127.0.0.1:{int(gateway_port)}/v1/chat/completions"
    body = json.dumps(
        {"model": model, "messages": [{"role": "user", "content": "qioqio probe"}], "stream": False}
    ).encode("utf-8")
    request = urllib.request.Request(
        url,
        data=body,
        headers={"Content-Type": "application/json", "X-Mock-App": "qioqio-onboarding"},
        method="POST",
    )
    started = time.time()
    try:
        with urllib.request.urlopen(request, timeout=10.0) as response:
            marker = response.headers.get("X-Mock-Request-Id", "")
            response.read()
            return {
                "ok": True,
                "ttftMs": round((time.time() - started) * 1000, 3),
                "marker": marker,
            }
    except urllib.error.HTTPError as exc:
        return {"ok": False, "ttftMs": round((time.time() - started) * 1000, 3), "marker": "", "error": f"HTTP {exc.code}"}
    except (urllib.error.URLError, OSError) as exc:
        return {"ok": False, "ttftMs": round((time.time() - started) * 1000, 3), "marker": "", "error": str(exc)[:200]}
