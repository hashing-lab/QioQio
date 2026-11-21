"""Metadata-only logging and in-memory counters for the mock gateway."""

from __future__ import annotations

import json
import threading
import time
from collections import Counter, deque
from pathlib import Path
from typing import Any

# Anything not in this allowlist is dropped before it can reach disk or /stats.
# In particular: prompts, request bodies, headers, API keys, cookies and OAuth
# tokens are never logged.
ALLOWED_KEYS = frozenset(
    {
        "ts",
        "event",
        "request_id",
        "protocol",
        "host",
        "path",
        "method",
        "pid",
        "process",
        "process_path",
        "original_model",
        "routed_model",
        "score",
        "reason",
        "stream",
        "message_count",
        "prompt_chars",
        "tool_count",
        "tool_names",
        "status",
        "duration_ms",
        "client_disconnected",
        "bytes_sent",
        "error",
        "capture_mode",
        "gateway",
        "tool_mode",
        "tool_name",
        "transport",
        "interception",
        "upstream",
        "message_type",
        "event_type",
        "response_id",
        "previous_response_id",
        "generate",
        "events_sent",
        "interrupted",
        "close_code",
        "ws_upstream",
        "application",
        "application_source",
        "application_confidence",
        "launch_session_id",
        "endpoint_id",
        "decision",
        "phase",
        "port",
        "request_modified",
        "body_bytes",
        "websocket",
        # stage 4: policy trace / strategy / usage metadata (never bodies or
        # credentials; values are curated by mock_gateway before logging)
        "strategy",
        "selected_rule_id",
        "provider",
        "route_mode",
        "fallback_provider",
        "fallback_reason",
        "ttft_ms",
        "tokens_in",
        "tokens_out",
        "tokens_cached",
        "usage_quality",
        "usage_method",
    }
)


def sanitize_record(record: dict[str, Any]) -> dict[str, Any]:
    return {key: value for key, value in record.items() if key in ALLOWED_KEYS}


class JsonlLog:
    def __init__(self, path: str | Path | None):
        self.path = Path(path) if path else None
        self._lock = threading.Lock()
        if self.path:
            self.path.parent.mkdir(parents=True, exist_ok=True)

    def write(self, record: dict[str, Any]) -> None:
        if not self.path:
            return
        clean = sanitize_record(record)
        line = json.dumps(clean, ensure_ascii=False, separators=(",", ":"))
        with self._lock:
            with self.path.open("a", encoding="utf-8") as handle:
                handle.write(line + "\n")
                handle.flush()


class Stats:
    def __init__(self, recent: int = 100):
        self._lock = threading.Lock()
        self.started_at = time.time()
        self.requests = 0
        self.streams = 0
        self.client_disconnects = 0
        self.errors = 0
        self.by_protocol: Counter[str] = Counter()
        self.by_route: Counter[str] = Counter()
        self.recent: deque[dict[str, Any]] = deque(maxlen=recent)

    def record(self, record: dict[str, Any]) -> None:
        with self._lock:
            self.requests += 1
            if record.get("stream"):
                self.streams += 1
            if record.get("client_disconnected"):
                self.client_disconnects += 1
            if record.get("error"):
                self.errors += 1
            protocol = str(record.get("protocol") or "unknown")
            route = str(record.get("routed_model") or "unrouted")
            self.by_protocol[protocol] += 1
            self.by_route[route] += 1
            self.recent.append(sanitize_record(record))

    def snapshot(self) -> dict[str, Any]:
        with self._lock:
            return {
                "started_at": self.started_at,
                "uptime_s": round(time.time() - self.started_at, 3),
                "requests": self.requests,
                "streams": self.streams,
                "client_disconnects": self.client_disconnects,
                "errors": self.errors,
                "by_protocol": dict(self.by_protocol),
                "by_route": dict(self.by_route),
                "recent": list(self.recent),
            }
