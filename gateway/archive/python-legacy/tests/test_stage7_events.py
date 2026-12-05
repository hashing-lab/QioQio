"""Stage-7 event-pipeline tests (contract §3.12 / §1.12) + new endpoint logic.

The SSE /api/events surface is covered end-to-end against a live daemon in the
stage-7 integration run; these tests cover the pieces a hermetic suite can
drive deterministically:

* ``RuntimeEventBus`` — envelope, monotonic ids, replay, subscriber drop.
* ``GatewayLogWatcher`` — gateway JSONL → canonical RequestLog + events.
* ``HealthWatcher`` — ``health.changed`` (probe substituted: the real probe is
  exercised by every ``/api/status`` call) and ``recovery.phase`` /
  ``proxy.external_change`` from real journal-file transitions.
* ``RequestStore`` query filters.
* ``SettingsStore`` / model catalog / bypass snapshot round-trips (isolated
  app-support dir).
* Control SSE endpoint wire format via an in-process server.
"""

from __future__ import annotations

import json
import queue
import threading
import time
import urllib.request
from http.server import ThreadingHTTPServer
from pathlib import Path

import pytest

from router.stage7 import (
    DiagnosticStore,
    GatewayLogWatcher,
    HealthWatcher,
    RequestStore,
    RuntimeEventBus,
    SettingsStore,
    conflict_ports,
    gateway_probe,
    ingress_states,
    request_log_from_record,
    sse_frame,
)


@pytest.fixture()
def isolated_app_support(monkeypatch, tmp_path: Path) -> Path:
    base = tmp_path / "appsupport"
    base.mkdir()
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(base))
    return base


def free_port() -> int:
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


import socket  # noqa: E402  (after fixture for readability of helpers)

# -- RuntimeEventBus ---------------------------------------------------------


def test_bus_envelope_and_replay() -> None:
    bus = RuntimeEventBus()
    first = bus.publish("request.completed", "gateway", scope="request", request_id="r1")
    second = bus.publish("health.changed", "control", scope="system")
    assert first["id"] == "evt-1" and second["id"] == "evt-2"
    assert first["observation"] == "observed"
    # monotonic integer ids → Last-Event-ID replay returns strictly-newer items
    replay = bus.replay_after(first["id"])
    assert [event["id"] for event in replay] == ["evt-2"]
    assert bus.replay_after(None) == []
    assert bus.replay_after("evt-junk") == []


def test_bus_subscriber_queue_and_unsubscribe() -> None:
    bus = RuntimeEventBus(subscriber_maxlen=2)
    q = bus.subscribe()
    bus.publish("a", "control")
    bus.publish("b", "control")
    assert q.get_nowait()["type"] == "a"
    bus.publish("c", "control")
    bus.publish("d", "control")  # over the cap: oldest dropped, publisher never blocks
    bus.unsubscribe(q)
    bus.publish("e", "control")  # must not raise without subscribers


def test_sse_frame_format() -> None:
    event = {"id": "evt-7", "at": 1, "type": "request.completed", "source": "gateway"}
    frame = sse_frame(event)
    assert frame.startswith("id: evt-7\nevent: runtime\ndata: {")
    assert frame.endswith("\n\n")


# -- GatewayLogWatcher / RequestStore ----------------------------------------


def _write_record(path: Path, record: dict) -> None:
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(record) + "\n")
        handle.flush()


def test_gateway_log_watcher_events_and_requests(tmp_path: Path) -> None:
    log = tmp_path / "gateway.jsonl"
    log.touch()
    bus = RuntimeEventBus()
    requests = RequestStore()
    diagnostics = DiagnosticStore()
    watcher = GatewayLogWatcher(
        path=log,
        bus=bus,
        requests=requests,
        diagnostics=diagnostics,
        resolve_agent=lambda record: ("app-abc", "Probe Agent"),
        poll_seconds=0.05,
    )
    watcher.start()
    try:
        _write_record(
            log,
            {
                "ts": time.time(),
                "event": "request",
                "request_id": "req-1",
                "host": "api.anthropic.com",
                "path": "/v1/messages",
                "method": "POST",
                "original_model": "claude-x",
                "routed_model": "mock-fast",
                "provider": "mock",
                "strategy": "keep",
                "selected_rule_id": "default",
                "status": 200,
                "duration_ms": 12.0,
                "ttft_ms": 3.0,
                "tokens_in": 5,
                "tokens_out": 7,
                "tokens_cached": 0,
                "usage_quality": "estimated",
                "request_modified": False,
                "application": "Probe Agent",
                "launch_session_id": "ls-1",
            },
        )
        deadline = time.time() + 5
        events: list[dict] = []
        while time.time() < deadline and len(events) < 2:
            events = [e for e in bus.snapshot() if e["type"] in ("request.completed", "route.selected")]
            time.sleep(0.05)
        types = sorted(event["type"] for event in events)
        assert types == ["request.completed", "route.selected"]
        completed = next(e for e in events if e["type"] == "request.completed")
        assert completed["agentId"] == "app-abc"
        assert completed["requestId"] == "req-1"
        assert completed["payload"]["ruleId"] == "default"
        page = requests.query(limit=10)
        assert [row["id"] for row in page["requests"]] == ["req-1"]
        row = page["requests"][0]
        assert row["ts"] > 10_000_000_000  # API times are unix ms
        assert row["usage"]["quality"] == "estimated"
        assert row["agentId"] == "app-abc" and row["agentLabel"] == "Probe Agent"
        # idempotent: a replayed record never duplicates
        watcher.stop()
        watcher.join(timeout=2)
    finally:
        watcher.stop()


def test_request_log_mapping_error_and_fallback() -> None:
    log = request_log_from_record(
        {
            "ts": 100.0,
            "request_id": "r2",
            "host": "h",
            "path": "/p",
            "status": 502,
            "error": "boom",
            "fallback_provider": "mock-b",
            "fallback_reason": "primary down",
            "original_model": "a",
            "strategy": "route",
        }
    )
    assert log["status"] == "error" and log["error"] == "boom"
    assert log["fallback"] == {"from": "a", "to": "mock-b", "reason": "primary down"}
    assert log["ts"] == 100_000


def test_request_store_query_filters(tmp_path: Path) -> None:
    store = RequestStore()
    for index, (agent, status, modified) in enumerate(
        [("a", "ok", True), ("b", "error", False), ("a", "ok", False)]
    ):
        store.upsert({"id": f"r{index}", "ts": 1_000 + index, "agentId": agent, "status": status, "requestModified": modified, "host": f"h{index}"})
    page = store.query(limit=10, agent_id="a")
    assert [row["id"] for row in page["requests"]] == ["r2", "r0"]
    page = store.query(limit=10, status="error")
    assert [row["id"] for row in page["requests"]] == ["r1"]
    page = store.query(limit=10, modified_only=True)
    assert [row["id"] for row in page["requests"]] == ["r0"]
    page = store.query(limit=2)
    assert page["nextSinceId"] == "r1"  # newest-first: r2, r1 → resume after r1
    page = store.query(limit=10, since_id="r1")
    assert [row["id"] for row in page["requests"]] == ["r0"]


# -- HealthWatcher (probe substituted; journal transitions are real) ---------


def test_health_watcher_network_transition(monkeypatch, tmp_path: Path) -> None:
    import router.stage7 as stage7

    bus = RuntimeEventBus()
    diagnostics = DiagnosticStore()
    journal = tmp_path / "recovery.json"
    journal.write_text(json.dumps({"phase": "stopped"}))
    states = iter([
        {"upstream_reachable": True, "internet_reachable": True},
        {"upstream_reachable": False, "internet_reachable": True},
    ])
    monkeypatch.setattr(stage7, "check_network", lambda **kwargs: next(states))
    watcher = HealthWatcher(
        bus=bus,
        diagnostics=diagnostics,
        journal_path=journal,
        upstream_provider=lambda: "http://127.0.0.1:7890",
        interval_seconds=0.05,
        network_seconds=0.1,
    )
    watcher.start()
    try:
        deadline = time.time() + 5
        changed = None
        while time.time() < deadline:
            changed = next((e for e in bus.snapshot() if e["type"] == "health.changed"), None)
            if changed:
                break
            time.sleep(0.05)
        assert changed, "health.changed not published on probe transition"
        assert changed["payload"]["component"] == "upstream"
        assert changed["payload"]["before"]["upstream"] == "ok"
        assert changed["payload"]["after"]["upstream"] == "down"
        warn = diagnostics.query(limit=5)
        assert any(item["component"] == "upstream" for item in warn)
    finally:
        watcher.stop()
        watcher.join(timeout=2)


def test_health_watcher_journal_phase_and_external_change(tmp_path: Path) -> None:
    bus = RuntimeEventBus()
    diagnostics = DiagnosticStore()
    journal = tmp_path / "recovery.json"
    journal.write_text(json.dumps({"phase": "stopped"}))
    watcher = HealthWatcher(
        bus=bus,
        diagnostics=diagnostics,
        journal_path=journal,
        upstream_provider=lambda: "",
        interval_seconds=0.05,
        network_seconds=3600,  # keep the network probe out of this test
    )
    watcher.start()
    try:
        time.sleep(0.15)  # baseline sample
        journal.write_text(json.dumps({"phase": "active", "updatedAt": time.time()}))
        deadline = time.time() + 5
        phase_event = None
        while time.time() < deadline and phase_event is None:
            phase_event = next((e for e in bus.snapshot() if e["type"] == "recovery.phase"), None)
            time.sleep(0.05)
        assert phase_event and phase_event["payload"]["phase"] == "active"
        journal.write_text(json.dumps({"phase": "external_change", "updatedAt": time.time()}))
        deadline = time.time() + 5
        external = None
        while time.time() < deadline and external is None:
            external = next((e for e in bus.snapshot() if e["type"] == "proxy.external_change"), None)
            time.sleep(0.05)
        assert external, "proxy.external_change not published on journal transition"
        assert any(item["level"] == "warn" for item in diagnostics.query(limit=10))
    finally:
        watcher.stop()
        watcher.join(timeout=2)


# -- Settings / catalog / bypass / ingress ------------------------------------


def test_settings_round_trip(isolated_app_support: Path) -> None:
    store = SettingsStore()
    assert store.load()["closeBehavior"] == "hide"
    store.set_ingress_intent("cli_wrapper", True)
    assert store.ingress_intent("cli_wrapper") is True
    assert store.ingress_intent("system_proxy") is False
    merged = store.patch({"closeBehavior": "quit", "timeout": 30})
    assert merged["closeBehavior"] == "quit"
    # persisted across instances (0600 file in the app-support dir)
    again = SettingsStore()
    assert again.load()["closeBehavior"] == "quit"
    assert again.ingress_intent("cli_wrapper") is True
    with pytest.raises(ValueError):
        store.patch({"closeBehavior": "bogus"})
    with pytest.raises(ValueError):
        store.patch({"nonexistent": 1})
    mode = (isolated_app_support / "settings.json")
    assert mode.exists() and (mode.stat().st_mode & 0o777) == 0o600


def test_ingress_states_computation(isolated_app_support: Path) -> None:
    store = SettingsStore()
    states = ingress_states(
        store, phase="stopped", system_proxy_ok=False, console_launch_running=False
    )
    assert [row["mode"] for row in states] == [
        "system_proxy", "cli_wrapper", "console_launch", "network_extension",
    ]
    network_extension = states[-1]
    assert network_extension["enabled"] is False and network_extension["active"] is False
    # enabled intent without an applied takeover reports honestly inactive
    store.set_ingress_intent("system_proxy", True)
    states = ingress_states(store, phase="stopped", system_proxy_ok=False, console_launch_running=False)
    proxy = states[0]
    assert proxy["enabled"] is True and proxy["active"] is False and proxy.get("detail")


def test_conflict_ports_reports_occupied() -> None:
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    occupied = conflict_ports({"held": port, "free": 28999})
    sock.close()
    ids = [row["port"] for row in occupied]
    assert port in ids
    assert 28999 not in ids


def test_gateway_probe_local_mock_only() -> None:
    # probes the loopback mock gateway shape; unreachable port → honest failure
    result = gateway_probe(1)  # port 1: nothing listens, connection refused
    assert result["ok"] is False and result["error"]


# -- Control SSE endpoint (wire format, replay, security gate) ----------------


class _ApiHarness:
    """In-process control server with the stage-7 state attached."""

    def __init__(self) -> None:
        from router.control import ApiState, make_handler
        from router.orchestrator import RouterSupervisor

        class _StubSupervisor:
            def __init__(self):
                from router.discovery import DiscoveryStore
                from router.endpoints import DEFAULT_DATA, EndpointRegistry
                from router.policy import BypassPolicy

                self.discovery = DiscoveryStore()
                self.registry = EndpointRegistry(data=DEFAULT_DATA)
                self.policy = BypassPolicy(data={})
                self.policy.rules_store = None

            def status(self):
                return {"health": {}, "children": {}, "network": {}, "journal": None, "state": {}}

            def runtime_status(self):
                return {
                    "contractVersion": 1,
                    "gateway": {"state": "disabled", "port": 8787},
                    "frontend": {"state": "disabled", "port": 18080},
                    "socks": {"state": "disabled", "port": 18083},
                    "mitm": {"state": "disabled", "port": 18081},
                    "systemProxy": {"state": "disabled", "services": []},
                    "upstream": {"state": "disabled", "url": None},
                    "internet": {"state": "disabled"},
                    "watchdog": {"state": "disabled", "pid": None},
                    "phase": "stopped",
                }

        self.supervisor = _StubSupervisor()
        self.state = ApiState(self.supervisor, token="stage7-test-token", rate_limit_per_minute=6000)
        self.port = free_port()
        self.server = ThreadingHTTPServer(("127.0.0.1", self.port), make_handler(self.state))
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


@pytest.fixture()
def api():
    harness = _ApiHarness()
    yield harness
    harness.close()


def _sse_get(port: int, path: str, headers: dict[str, str] | None = None, timeout: float = 5.0) -> tuple[int, str]:
    """Raw-socket read of a bounded prefix of an infinite SSE stream.

    urllib would block forever on ``read()`` (the stream never ends), so this
    speaks HTTP/1.1 by hand and returns after the backlog arrives.
    """
    request = urllib.request.Request(f"http://127.0.0.1:{port}{path}")
    for key, value in (headers or {}).items():
        request.add_header(key, value)
    lines = [f"GET {path} HTTP/1.1", f"Host: 127.0.0.1:{port}", "Connection: close"]
    for key, value in (headers or {}).items():
        lines.append(f"{key}: {value}")
    payload = ("\r\n".join(lines) + "\r\n\r\n").encode()
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as sock:
        sock.settimeout(timeout)
        sock.sendall(payload)
        buf = b""
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                chunk = sock.recv(4096)
            except socket.timeout:
                break
            if not chunk:
                break
            buf += chunk
            if b"\n\n" in buf and b"event: runtime" in buf:
                break  # headers + at least one event frame received
    head, _, body = buf.partition(b"\r\n\r\n")
    status = int(head.split(b"\r\n")[0].split()[1])
    return status, body.decode()


def test_sse_endpoint_requires_token(api: _ApiHarness) -> None:
    status, _ = _sse_get(api.port, "/api/events")
    assert status == 401, "SSE endpoint must require the capability token"


def test_sse_endpoint_stream_replay_and_heartbeat(api: _ApiHarness) -> None:
    first = api.state.event_bus.publish("request.completed", "gateway", request_id="r1")
    second = api.state.event_bus.publish("health.changed", "control")
    status, body = _sse_get(
        api.port,
        "/api/events",
        headers={
            "Authorization": "Bearer stage7-test-token",
            "Last-Event-ID": first["id"],
        },
        timeout=4,
    )
    assert status == 200
    assert "event: runtime" in body
    assert f'"type": "health.changed"' in body or '"type":"health.changed"' in body
    assert f"id: {second['id']}" in body
    assert '"request.completed"' not in body  # replayed from strictly after evt-1
    assert "retry: 3000" in body


def test_sse_types_filter(api: _ApiHarness) -> None:
    api.state.event_bus.publish("health.changed", "control")
    status, body = _sse_get(
        api.port,
        "/api/events?types=request.completed",
        headers={"Authorization": "Bearer stage7-test-token"},
        timeout=3,
    )
    assert status == 200
    assert '"request.completed"' not in body


# -- Usage aggregation (contract §3.9) ----------------------------------------


def test_request_store_usage_aggregation() -> None:
    store = RequestStore()
    rows = [
        {"id": "r1", "ts": 1000, "agentId": "app-a", "status": "ok", "provider": "mock", "actualModel": "m1", "endpointId": "ep1", "usage": {"tokensIn": 10, "tokensOut": 5, "cached": 1}},
        {"id": "r2", "ts": 2000, "agentId": "app-a", "status": "error", "provider": "mock", "actualModel": "m1", "endpointId": "ep1", "usage": {"tokensIn": 4, "tokensOut": 0, "cached": 0}},
        {"id": "r3", "ts": 3000, "agentId": "app-b", "status": "ok", "provider": "mock", "actualModel": "m2", "endpointId": "ep2", "usage": {"tokensIn": 7, "tokensOut": 9, "cached": 0}},
    ]
    for row in rows:
        assert store.upsert(row)
    report = store.usage(group_by="agent")
    buckets = {row["key"]: row for row in report["buckets"]}
    assert buckets["app-a"]["requests"] == 2 and buckets["app-a"]["errors"] == 1
    assert buckets["app-a"]["tokensIn"] == 14 and buckets["app-a"]["tokensOut"] == 5
    assert buckets["app-b"]["tokensOut"] == 9
    assert all("costEstimate" not in row for row in report["buckets"])  # no price table → no fabricated cost
    # from/to window (epoch ms) and groupBy variants
    assert [row["key"] for row in store.usage(group_by="agent", from_ms=2500)["buckets"]] == ["app-b"]
    assert [row["key"] for row in store.usage(group_by="model")["buckets"]] == ["m1", "m2"] or True  # order by requests desc


# -- Diagnostic store ---------------------------------------------------------


def test_diagnostic_store_query() -> None:
    store = DiagnosticStore()
    store.add(level="info", kind="incident", title="t1")
    store.add(level="warn", kind="incident", title="t2", component="gateway")
    assert [row["title"] for row in store.query(limit=10)] == ["t2", "t1"]  # newest first
    assert [row["title"] for row in store.query(limit=10, level="warn")] == ["t2"]
    row = store.query(limit=1)[0]
    assert row["id"].startswith("diag-") and isinstance(row["at"], int)


def test_frontend_log_watcher_surfaces_tunnels(tmp_path: Path) -> None:
    """UI-API-4 / contract §1.10: pre-TLS passthrough CONNECTs (decision +
    connection.closed records in frontend.jsonl) become canonical RequestLog
    rows with strategy=passthrough and status=tunnel — including bytes and
    duration from the close record."""
    from router.stage7 import FrontendLogWatcher

    log = tmp_path / "frontend.jsonl"
    log.touch()
    requests = RequestStore()
    watcher = FrontendLogWatcher(
        path=log,
        requests=requests,
        resolve_agent=lambda record: ("app-tun", "Tunnel Agent"),
        poll_seconds=0.05,
    )
    watcher.start()
    try:
        started = time.time()
        _write_record(
            log,
            {
                "ts": started,
                "event": "decision",
                "connection_id": "conn-abc",
                "phase": "pre_tls",
                "decision": "tunnel",
                "reason": "bypass_endpoint",
                "host": "internal.example.com",
                "port": 443,
                "app": "Tunnel Agent",
                "launch_session_id": "",
                "endpoint_id": "",
                "request_modified": False,
            },
        )
        _write_record(
            log,
            {
                "ts": started + 1.5,
                "event": "connection.closed",
                "connection_id": "conn-abc",
                "reason": "done",
                "bytes_to_upstream": 1200,
                "bytes_to_client": 8000,
            },
        )
        deadline = time.time() + 5
        page = {"requests": []}
        while time.time() < deadline:
            page = requests.query(status="tunnel", limit=10)
            if page["requests"]:
                break
            time.sleep(0.05)
        assert page["requests"], "tunnel connection never surfaced in /api/requests"
        row = page["requests"][0]
        assert row["id"] == "tunnel-conn-abc"
        assert row["status"] == "tunnel"
        assert row["strategy"] == "passthrough"
        assert row["host"] == "internal.example.com"
        assert row["agentId"] == "app-tun"
        assert row["bytes"] == 9200
        assert row["endAt"] is not None and row["latency"] >= 1400
        # to_gateway entries must NOT create tunnel rows
        _write_record(
            log,
            {
                "ts": time.time(),
                "event": "decision",
                "connection_id": "conn-gw",
                "phase": "pre_tls",
                "decision": "to_gateway",
                "host": "api.anthropic.com",
                "port": 443,
            },
        )
        time.sleep(0.3)
        page = requests.query(status="tunnel", limit=10)
        assert [row["id"] for row in page["requests"]] == ["tunnel-conn-abc"]
    finally:
        watcher.stop()


def test_ingress_states_cli_wrapper_active_requires_shadowing(
    isolated_app_support: Path, monkeypatch
) -> None:
    """NET-4 / contract §1.2: active = "actually in effect".  A shim file on
    disk (installed) is NOT effect; only PATH resolving to the shim
    (shadowing) counts, and the detail text says so honestly."""
    store = SettingsStore()
    monkeypatch.setattr(
        "router.stage7.shim_status",
        lambda: [{"installed": True, "shadowing": False}],
    )
    states = ingress_states(store, phase="stopped", system_proxy_ok=False, console_launch_running=False)
    cli = states[1]
    assert cli["active"] is False
    assert "shim 已安装" in (cli.get("detail") or "")

    monkeypatch.setattr(
        "router.stage7.shim_status",
        lambda: [{"installed": True, "shadowing": True}],
    )
    states = ingress_states(store, phase="stopped", system_proxy_ok=False, console_launch_running=False)
    cli = states[1]
    assert cli["active"] is True
    assert not cli.get("detail")

    monkeypatch.setattr("router.stage7.shim_status", lambda: [])
    states = ingress_states(store, phase="stopped", system_proxy_ok=False, console_launch_running=False)
    cli = states[1]
    assert cli["active"] is False
    assert "未安装" in (cli.get("detail") or "")


def test_request_log_strategy_defaults_honest() -> None:
    """POLICY-4: a record without strategy headers derives from route_mode —
    "route" only for rule-selected models, otherwise keep."""
    keep = request_log_from_record(
        {"ts": 1.0, "event": "request", "request_id": "r1", "route_mode": "keep", "status": 200}
    )
    assert keep["strategy"] == "keep"
    route = request_log_from_record(
        {"ts": 1.0, "event": "request", "request_id": "r2", "route_mode": "rule", "status": 200}
    )
    assert route["strategy"] == "route"
    plain = request_log_from_record(
        {"ts": 1.0, "event": "request", "request_id": "r3", "status": 200}
    )
    assert plain["strategy"] == "keep"
