"""Stage 3 tests for the Control API launch surface additions.

Covers the port contract §5 mapping (pool exhaustion -> 409
``launch_pool_exhausted``), the session-events endpoint, and the canonical
field additions on the LaunchSession payload.  Uses a stub launcher so no
process is ever spawned here.
"""

from __future__ import annotations

import json
import socket
import threading
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer

import pytest

from router.control import ApiState, make_handler
from router.discovery import DiscoveryStore
from router.endpoints import DEFAULT_DATA, EndpointRegistry
from router.launch import LaunchPoolExhausted, LaunchRequest
from router.policy import BypassPolicy

from tests.test_control import request  # reuse the stage-1 request helper shape

TOKEN = "test-capability-token"


class StubSupervisor:
    def __init__(self, discovery, registry, policy):
        self.discovery = discovery
        self.registry = registry
        self.policy = policy

    def status(self):
        return {"health": {"frontend": True}}


class StubLauncher:
    """Launch surface without spawning anything (monkeypatched onto ApiState)."""

    def __init__(self, *, exhaust: bool = False, session: dict | None = None, events: list | None = None):
        self.exhaust = exhaust
        self.session_record = session
        self.events = events or []
        self.launched: list[LaunchRequest] = []

    def launch(self, request: LaunchRequest):
        self.launched.append(request)
        if self.exhaust:
            raise LaunchPoolExhausted("launch pool [18100,18199] exhausted")
        return dict(self.session_record or {})

    def stop(self, session_id):
        record = dict(self.session_record or {})
        record.update({"launchSessionId": session_id, "status": "stopped"})
        return record

    def sessions(self):
        return [dict(self.session_record)] if self.session_record else []

    def session(self, session_id):
        record = dict(self.session_record or {})
        return record if record.get("launchSessionId") == session_id else None

    def recent_events(self, session_id=None, limit=200):
        return [e for e in self.events if e.get("launchSessionId") == session_id]


SESSION = {
    "launchSessionId": "launch-abc",
    "id": "launch-abc",
    "rootPid": 4321,
    "processStartTime": 1700000000.0,
    "executablePath": "/opt/agents/codex",
    "executable": "/opt/agents/codex",
    "name": "codex",
    "args": ["--model", "gpt-5"],
    "cwd": "/tmp/work",
    "proxyPort": 18100,
    "portSource": "pool",
    "status": "running",
    "source": "cli_wrapper",
    "confidence": "authoritative",
    "startedAt": "2026-11-21T00:00:00+0800",
    "descendants": [],
}

EVENTS = [
    {"id": "evt-1", "at": 1.0, "type": "session.launched", "source": "launch",
     "launchSessionId": "launch-abc", "observation": "observed", "payload": {}},
    {"id": "evt-2", "at": 2.0, "type": "session.stopped", "source": "launch",
     "launchSessionId": "launch-abc", "observation": "observed", "payload": {}},
]


@pytest.fixture()
def api(tmp_path, monkeypatch):
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    monkeypatch.setenv("AGENT_ROUTER_RUNTIME", str(tmp_path / "runtime"))
    discovery = DiscoveryStore(tmp_path / "discovery.jsonl")
    registry = EndpointRegistry(data=DEFAULT_DATA)
    policy = BypassPolicy(data={}, overrides_path=tmp_path / "overrides.json")
    state = ApiState(
        StubSupervisor(discovery, registry, policy),
        token=TOKEN,
        rate_limit_per_minute=10000,
    )
    state.launcher = StubLauncher(session=SESSION, events=EVENTS)
    server = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(state))
    server.daemon_threads = True
    state.server_port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield server.server_address[1], state
    server.shutdown()
    thread.join(timeout=3)
    server.server_close()


def test_launch_session_payload_carries_canonical_fields(api):
    port, _state = api
    status, body = request(port, "/api/launch/launch-abc")
    assert status == 200
    assert body["id"] == "launch-abc"
    assert body["launchSessionId"] == "launch-abc"
    assert body["executable"] == "/opt/agents/codex"
    assert body["source"] == "cli_wrapper"
    assert body["confidence"] == "authoritative"
    assert body["portSource"] == "pool"
    assert "contractVersion" in body


def test_session_events_endpoint_filters_by_session(api):
    port, _state = api
    status, body = request(port, "/api/launch/launch-abc/events")
    assert status == 200
    assert [event["id"] for event in body["events"]] == ["evt-1", "evt-2"]
    # Unknown sessions 404 on the events endpoint as well (session existence
    # is checked before the event ring is consulted).
    status, body = request(port, "/api/launch/launch-missing/events")
    assert status == 404
    assert body["error"] == "not_found"


def test_launch_pool_exhausted_maps_to_409_launch_pool_exhausted(api):
    port, state = api
    state.launcher = StubLauncher(exhaust=True)
    status, body = request(
        port,
        "/api/launch",
        method="POST",
        payload={"executable": "/opt/agents/codex", "args": []},
    )
    assert status == 409
    assert body["error"] == "launch_pool_exhausted"
    assert "18100" in body.get("detail", "")


def test_launch_post_passes_payload_and_returns_201(api):
    port, state = api
    status, body = request(
        port,
        "/api/launch",
        method="POST",
        payload={"executable": "/opt/agents/codex", "args": ["--model", "gpt-5"], "name": "codex"},
    )
    assert status == 201
    assert body["id"] == "launch-abc"
    sent = state.launcher.launched[0]
    assert sent.executable == "/opt/agents/codex"
    assert sent.args == ["--model", "gpt-5"]
    assert sent.source == "console_launch", "API launches stay console_launch by default"


def test_launch_post_accepts_optional_source_field(api):
    port, state = api
    status, _body = request(
        port,
        "/api/launch",
        method="POST",
        payload={"executable": "/opt/agents/codex", "source": "cli_wrapper"},
    )
    assert status == 201
    assert state.launcher.launched[0].source == "cli_wrapper"


def test_stop_session_endpoint_uses_stub_launcher(api):
    port, _state = api
    status, body = request(port, "/api/launch/launch-abc/stop", method="POST", payload={})
    assert status == 200
    assert body["status"] == "stopped"
    assert body["launchSessionId"] == "launch-abc"


def test_session_detail_404_for_unknown_id(api):
    port, _state = api
    status, body = request(port, "/api/launch/does-not-exist")
    assert status == 404
    assert body["error"] == "not_found"
