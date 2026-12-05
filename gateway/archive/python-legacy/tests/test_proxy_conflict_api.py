"""Stage-5 tests for the control-API proxy endpoints (contract §3.2).

In-process ThreadingHTTPServer + stub supervisor (no real system proxy):
  GET  /api/proxy/current
  GET  /api/proxy/backup
  POST /api/proxy/retake
  POST /api/proxy/conflict/resolve   {action, confirm}
  POST /api/takeover                 {dryRun, takeoverSocks}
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
from router.system_proxy import ExternalProxyChange, Snapshot, SystemProxyError


TOKEN = "test-capability-token"


def free_port() -> int:
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


class StubManager:
    """Fake scproxy manager with a controllable helper-built flag."""

    def __init__(self, helper_built: bool = False):
        self.helper_built = helper_built
        self.snapshot_payload = {
            "capturedAt": "2026-11-21T00:00:00Z",
            "active": {"HTTPEnable": 1, "HTTPPort": 18080},
            "services": [{"name": "Wi-Fi", "serviceId": "id", "config": {}}],
        }
        self.snapshots_taken = 0

    @property
    def helper(self):
        if self.helper_built:
            return __import__("pathlib").Path("/nonexistent-does-not-matter") if False else _ExistingPath()
        return _MissingPath()

    def snapshot(self):
        self.snapshots_taken += 1
        return Snapshot(
            captured_at=self.snapshot_payload["capturedAt"],
            active=self.snapshot_payload["active"],
            services=self.snapshot_payload["services"],
        )


class _PathStub:
    def __init__(self, exists: bool):
        self._exists = exists

    def exists(self) -> bool:
        return self._exists


class _ExistingPath(_PathStub):
    def __init__(self):
        super().__init__(True)


class _MissingPath(_PathStub):
    def __init__(self):
        super().__init__(False)


class StubJournal:
    def __init__(self, payload: dict | None = None):
        self.path = _PathLabel("/tmp/recovery.json")
        self.payload = payload

    def load(self):
        return self.payload


class _PathLabel:
    def __init__(self, label: str):
        self.label = label

    def __str__(self):
        return self.label


class _Unused:
    """Placeholder for supervisor attributes the API touches but never uses."""


class StubSupervisor:
    """Supervisor surface consumed by the proxy endpoints."""

    def __init__(
        self,
        *,
        manager=None,
        journal=None,
        transaction_error: Exception | None = None,
    ):
        from router.endpoints import DEFAULT_DATA, EndpointRegistry
        from router.policy import BypassPolicy

        self.discovery = _Unused()
        self.registry = EndpointRegistry(data=DEFAULT_DATA)
        self.policy = BypassPolicy(data={})
        self.policy.rules_store = None
        self.manager = manager
        self.journal = journal
        self.transaction_error = transaction_error
        self.transactions: list[dict] = []
        self.resolutions: list[dict] = []

    def status(self):
        return {"health": {"frontend": True}}

    def runtime_status(self):
        return {"systemProxy": {"state": "ok"}, "phase": "active"}

    def takeover_transaction(self, *, dry_run=False, start_watchdog=True, socks=False):
        if self.transaction_error is not None:
            raise self.transaction_error
        self.transactions.append({"dry_run": dry_run, "socks": socks})
        return ["Wi-Fi"]

    def restore_proxy(self):
        return {"restored": True, "network": {}, "phase": "restored"}

    def resolve_conflict(self, action, *, confirm=False):
        self.resolutions.append({"action": action, "confirm": confirm})
        return {"resolution": action}


@pytest.fixture()
def api(tmp_path, monkeypatch):
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    state_holder = {}

    def make(supervisor):
        state = ApiState(
            supervisor,
            token=TOKEN,
            rate_limit_per_minute=10000,
        )
        server = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(state))
        server.daemon_threads = True
        state.server_port = server.server_address[1]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        return server, thread, server.server_address[1]

    return make


def close(server, thread):
    server.shutdown()
    thread.join(timeout=3)
    server.server_close()


def request(port, path, method="GET", payload=None):
    data = json.dumps(payload).encode() if payload is not None else None
    headers = {"Authorization": f"Bearer {TOKEN}"}
    if data:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}", data=data, method=method, headers=headers
    )
    try:
        with urllib.request.urlopen(req, timeout=5) as response:
            return response.status, json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read() or b"{}")


# -- GET /api/proxy/current -----------------------------------------------------


def test_proxy_current_requires_built_helper(api):
    supervisor = StubSupervisor(manager=StubManager(helper_built=False))
    server, thread, port = api(supervisor)
    try:
        status, body = request(port, "/api/proxy/current")
        assert status == 503
        assert body["error"] == "helper_not_built"
    finally:
        close(server, thread)


def test_proxy_current_returns_snapshot_document(api):
    supervisor = StubSupervisor(manager=StubManager(helper_built=True))
    server, thread, port = api(supervisor)
    try:
        status, body = request(port, "/api/proxy/current")
        assert status == 200
        assert body["capturedAt"] == "2026-11-21T00:00:00Z"
        assert body["active"]["HTTPPort"] == 18080
        assert body["services"][0]["name"] == "Wi-Fi"
    finally:
        close(server, thread)


# -- GET /api/proxy/backup ------------------------------------------------------


def test_proxy_backup_without_journal_404(api):
    supervisor = StubSupervisor(journal=StubJournal(None))
    server, thread, port = api(supervisor)
    try:
        status, body = request(port, "/api/proxy/backup")
        assert status == 404
        assert body["error"] == "no_backup"
    finally:
        close(server, thread)


def test_proxy_backup_returns_journal_snapshot(api):
    journal = StubJournal(
        {
            "phase": "active",
            "snapshot": {
                "capturedAt": "t0",
                "active": {"HTTPEnable": 0},
                "services": [],
            },
        }
    )
    supervisor = StubSupervisor(journal=journal)
    server, thread, port = api(supervisor)
    try:
        status, body = request(port, "/api/proxy/backup")
        assert status == 200
        # Contract §3.2: the Snapshot.to_dict shape at the top level, with
        # additive journal context.
        assert body["capturedAt"] == "t0"
        assert body["active"] == {"HTTPEnable": 0}
        assert body["services"] == []
        assert body["journalPhase"] == "active"
        assert body["journalPath"] == "/tmp/recovery.json"
    finally:
        close(server, thread)


# -- POST /api/takeover with takeoverSocks ---------------------------------------


def test_takeover_passes_takeover_socks_flag(api):
    supervisor = StubSupervisor()
    server, thread, port = api(supervisor)
    try:
        status, body = request(port, "/api/takeover", "POST", {"takeoverSocks": True})
        assert status == 200
        assert supervisor.transactions[0]["socks"] is True
        assert supervisor.transactions[0]["dry_run"] is False
        status, _ = request(port, "/api/takeover", "POST", {"dryRun": True})
        assert supervisor.transactions[-1]["dry_run"] is True
    finally:
        close(server, thread)


def test_takeover_socks_refused_without_frontend_maps_to_409(api):
    supervisor = StubSupervisor(
        transaction_error=SystemProxyError(
            "SOCKS takeover requested but the SOCKS5 frontend is not running"
        )
    )
    server, thread, port = api(supervisor)
    try:
        status, body = request(port, "/api/takeover", "POST", {"takeoverSocks": True})
        assert status == 409
        assert body["error"] == "operation_failed"
        assert "SOCKS5 frontend" in body["detail"]
    finally:
        close(server, thread)


# -- POST /api/proxy/retake ------------------------------------------------------


def test_proxy_retake_retries_transaction(api):
    supervisor = StubSupervisor()
    server, thread, port = api(supervisor)
    try:
        status, body = request(port, "/api/proxy/retake", "POST", {})
        assert status == 200
        assert body["services"] == ["Wi-Fi"]
        assert body["phase"] == "active"
    finally:
        close(server, thread)


# -- POST /api/proxy/conflict/resolve --------------------------------------------


def test_conflict_resolve_requires_action(api):
    supervisor = StubSupervisor()
    server, thread, port = api(supervisor)
    try:
        status, body = request(port, "/api/proxy/conflict/resolve", "POST", {})
        assert status == 400
        assert body["error"] == "invalid_action"
    finally:
        close(server, thread)


def test_conflict_resolve_restore_backup_requires_confirm(api):
    supervisor = StubSupervisor()
    server, thread, port = api(supervisor)
    try:
        status, body = request(
            port, "/api/proxy/conflict/resolve", "POST", {"action": "restore-backup"}
        )
        assert status == 400
        assert body["error"] == "confirmation_required"
        assert supervisor.resolutions == []
        status, body = request(
            port,
            "/api/proxy/conflict/resolve",
            "POST",
            {"action": "restore-backup", "confirm": True},
        )
        assert status == 200
        assert body["resolved"] is True
        assert supervisor.resolutions == [{"action": "restore-backup", "confirm": True}]
    finally:
        close(server, thread)


def test_conflict_resolve_keep_user_and_retake(api):
    supervisor = StubSupervisor()
    server, thread, port = api(supervisor)
    try:
        status, body = request(
            port, "/api/proxy/conflict/resolve", "POST", {"action": "keep-user"}
        )
        assert status == 200
        status, body = request(
            port, "/api/proxy/conflict/resolve", "POST", {"action": "retake"}
        )
        assert status == 200
        assert [item["action"] for item in supervisor.resolutions] == [
            "keep-user",
            "retake",
        ]
    finally:
        close(server, thread)


def test_conflict_resolve_unknown_action_maps_to_400(api):
    class FailingSupervisor(StubSupervisor):
        def resolve_conflict(self, action, *, confirm=False):
            raise ValueError(f"unknown conflict action: {action}")

    supervisor = FailingSupervisor()
    server, thread, port = api(supervisor)
    try:
        status, body = request(
            port, "/api/proxy/conflict/resolve", "POST", {"action": "nuke"}
        )
        assert status == 400
    finally:
        close(server, thread)


# -- external change mapping ------------------------------------------------------


def test_external_change_error_maps_to_409_external_change(api):
    supervisor = StubSupervisor(
        transaction_error=ExternalProxyChange("changed by another program")
    )
    server, thread, port = api(supervisor)
    try:
        status, body = request(port, "/api/proxy/retake", "POST", {})
        assert status == 409
        assert body["error"] == "external_change"
    finally:
        close(server, thread)
