"""Stage-1 Control API security tests: capability token, Host/Origin/CSRF
gates, CORS wildcard ban, rate limiting, body limits, contract headers,
secret redaction and config endpoint validation."""

import http.client
import json
import socket
import threading

import pytest
from http.server import ThreadingHTTPServer

from router.config import PortsConfig, QioqioConfig, save_qioqio_config
from router.control import ApiState, make_handler
from router.discovery import DiscoveryStore
from router.endpoints import EndpointRegistry, DEFAULT_DATA
from router.policy import BypassPolicy

TOKEN = "unit-test-capability-token-0123456789"


class StubSupervisor:
    def __init__(self, discovery, registry, policy):
        self.discovery = discovery
        self.registry = registry
        self.policy = policy

    def status(self):
        return {"health": {"frontend": True}}


def free_port():
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


def build_state(tmp_path, *, token=TOKEN, rate_limit=10000, config=None):
    discovery = DiscoveryStore(tmp_path / "discovery.jsonl")
    registry = EndpointRegistry(data=DEFAULT_DATA)
    policy = BypassPolicy(data={}, overrides_path=tmp_path / "overrides.json")
    return ApiState(
        StubSupervisor(discovery, registry, policy),
        token=token,
        rate_limit_per_minute=rate_limit,
        config=config,
    )


@pytest.fixture()
def server(tmp_path, monkeypatch):
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    config_file = tmp_path / "appsupport" / "config.json"
    monkeypatch.setattr("router.config.qioqio_config_file", lambda: config_file)
    state = build_state(tmp_path)
    httpd = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(state))
    httpd.daemon_threads = True
    state.server_port = httpd.server_address[1]
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    yield httpd, state
    httpd.shutdown()
    thread.join(timeout=3)
    httpd.server_close()


def req(port, path, method="GET", payload=None, headers=None, *, host=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    hdrs = dict(headers or {})
    body = None
    if payload is not None:
        body = json.dumps(payload).encode()
        hdrs.setdefault("Content-Type", "application/json")
    if host is not None:
        hdrs.setdefault("Host", host)
    conn.request(method, path, body=body, headers=hdrs)
    response = conn.getresponse()
    raw = response.read()
    conn.close()
    try:
        parsed = json.loads(raw or b"{}")
    except json.JSONDecodeError:
        parsed = {"raw": raw.decode("utf-8", "replace")[:200]}
    return response.status, parsed, dict(response.getheaders())


def auth(token=TOKEN):
    return {"Authorization": f"Bearer {token}"}


def test_health_is_anonymous(server):
    httpd, _ = server
    status, body, headers = req(httpd.server_address[1], "/api/health")
    assert status == 200
    assert body["contractVersion"] == 1
    assert headers.get("X-QioQio-Contract") == "1"


def test_reads_and_mutations_require_token(server):
    httpd, _ = server
    port = httpd.server_address[1]
    for method, path in (
        ("GET", "/api/status"),
        ("GET", "/api/discovery"),
        ("GET", "/api/config"),
        ("PATCH", "/api/applications/app-1"),
        ("POST", "/api/launch"),
        ("POST", "/api/shutdown"),
    ):
        status, body, _ = req(port, path, method=method, payload={} if method != "GET" else None)
        assert status == 401, (method, path, status, body)
        assert body["error"] == "unauthorized"


def test_invalid_token_rejected(server):
    httpd, _ = server
    status, body, _ = req(httpd.server_address[1], "/api/status", headers=auth("wrong-token"))
    assert status == 401


def test_valid_token_grants_access(server):
    httpd, _ = server
    port = httpd.server_address[1]
    status, body, _ = req(port, "/api/status", headers=auth())
    assert status == 200
    status, body, _ = req(port, "/api/endpoints", headers=auth())
    assert status == 200
    assert any(item["id"] == "openai-responses" for item in body["endpoints"])


def test_dns_rebinding_host_rejected(server):
    httpd, _ = server
    port = httpd.server_address[1]
    status, body, _ = req(port, "/api/health", host="attacker.example.com")
    assert status == 403
    assert body["error"] == "invalid_host"
    # A loopback address carrying a foreign hostname is equally rejected.
    status, body, _ = req(port, "/api/health", headers={"Host": "evil.example.com"})
    assert status == 403


def test_host_port_mismatch_rejected(server):
    httpd, state = server
    port = httpd.server_address[1]
    status, _, _ = req(port, "/api/health", headers={"Host": f"127.0.0.1:{port + 1}"})
    assert status == 403


def test_cross_origin_rejected(server):
    httpd, _ = server
    port = httpd.server_address[1]
    status, body, _ = req(port, "/api/health", headers={"Origin": "http://evil.example.com"})
    assert status == 403
    assert body["error"] == "forbidden_origin"


def test_loopback_origin_allowed_and_echoed_exactly(server):
    httpd, _ = server
    port = httpd.server_address[1]
    origin = f"http://127.0.0.1:{port}"
    status, _, headers = req(port, "/api/health", headers={"Origin": origin})
    assert status == 200
    assert headers.get("Access-Control-Allow-Origin") == origin
    assert headers.get("Access-Control-Allow-Origin") != "*"


def test_desktop_shell_origin_allowed(server):
    httpd, _ = server
    status, _, headers = req(
        httpd.server_address[1], "/api/health", headers={"Origin": "tauri://localhost"}
    )
    assert status == 200
    assert headers.get("Access-Control-Allow-Origin") == "tauri://localhost"


def test_preflight_options(server):
    httpd, _ = server
    port = httpd.server_address[1]
    status, _, headers = req(
        port,
        "/api/status",
        method="OPTIONS",
        headers={"Origin": f"http://127.0.0.1:{port}"},
    )
    assert status == 204
    assert headers.get("Access-Control-Allow-Origin") == f"http://127.0.0.1:{port}"
    assert "*" not in (headers.get("Access-Control-Allow-Methods") or "")
    status, _, _ = req(port, "/api/status", method="OPTIONS", headers={"Origin": "http://evil.example.com"})
    assert status == 403


def test_sec_fetch_site_cross_site_rejected(server):
    httpd, _ = server
    status, body, _ = req(
        httpd.server_address[1],
        "/api/health",
        headers={"Sec-Fetch-Site": "cross-site"},
    )
    assert status == 403
    assert body["error"] == "cross_site_request"


def test_sec_fetch_site_cross_site_with_valid_token_allowed(server):
    """UI-API-1: the desktop shell (tauri:// page → loopback API) produces
    cross-site-looking fetches.  A *valid* capability token restores trust;
    an invalid one stays rejected."""
    httpd, _ = server
    port = httpd.server_address[1]
    status, body, _ = req(
        port,
        "/api/status",
        headers={"Sec-Fetch-Site": "cross-site", "Authorization": f"Bearer {TOKEN}"},
    )
    assert status == 200  # the gate let an authenticated cross-site fetch through
    assert body.get("contractVersion") == 1
    status, body, _ = req(
        port,
        "/api/health",
        headers={"Sec-Fetch-Site": "cross-site", "Authorization": "Bearer wrong-token"},
    )
    assert status == 403
    assert body["error"] == "cross_site_request"


def test_rate_limit_returns_429(server, tmp_path, monkeypatch):
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport-ratelimit"))
    state = build_state(tmp_path / "rl", rate_limit=5)
    httpd = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(state))
    httpd.daemon_threads = True
    state.server_port = httpd.server_address[1]
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    try:
        codes = [req(httpd.server_address[1], "/api/health")[0] for _ in range(8)]
        assert codes[:5] == [200] * 5
        assert codes[5] == 429
    finally:
        httpd.shutdown()
        thread.join(timeout=3)
        httpd.server_close()


def test_body_size_limit(server):
    httpd, _ = server
    conn = http.client.HTTPConnection("127.0.0.1", httpd.server_address[1], timeout=5)
    conn.request(
        "POST",
        "/api/shutdown",
        headers={
            "Authorization": f"Bearer {TOKEN}",
            "Content-Type": "application/json",
            "Content-Length": str(1024 * 1024 + 1),
        },
    )
    response = conn.getresponse()
    body = response.read()
    conn.close()
    assert response.status == 400
    assert json.loads(body)["error"] == "invalid_body"


def test_non_json_content_type_rejected(server):
    httpd, _ = server
    conn = http.client.HTTPConnection("127.0.0.1", httpd.server_address[1], timeout=5)
    conn.request(
        "POST",
        "/api/shutdown",
        body=b"{}",
        headers={
            "Authorization": f"Bearer {TOKEN}",
            "Content-Type": "text/plain",
        },
    )
    response = conn.getresponse()
    body = response.read()
    conn.close()
    assert response.status == 415
    assert json.loads(body)["error"] == "unsupported_media_type"


def test_token_never_echoed_in_responses(server):
    httpd, _ = server
    port = httpd.server_address[1]
    for path in ("/api/health", "/api/status", "/api/config", "/api/discovery"):
        _, body, _ = req(port, path, headers=auth())
        assert TOKEN not in json.dumps(body), path


def test_config_get_patch_roundtrip(server):
    httpd, _ = server
    port = httpd.server_address[1]
    status, body, _ = req(port, "/api/config", headers=auth())
    assert status == 200
    assert body["ports"]["frontend"] == 18080
    assert body["ports"]["launchPool"] == [18100, 18199]
    # valid partial change
    status, body, _ = req(port, "/api/config", method="PATCH", payload={"ports": {"gateway": 8900}}, headers=auth())
    assert status == 200
    assert body["ports"]["gateway"] == 8900
    # invalid: duplicate service ports
    status, body, _ = req(
        port,
        "/api/config",
        method="PATCH",
        payload={"ports": {"gateway": 18080}},
        headers=auth(),
    )
    assert status == 400
    assert body["error"] == "invalid_config"
    # unknown port field rejected (schema validation)
    status, body, _ = req(
        port,
        "/api/config",
        method="PATCH",
        payload={"ports": {"port": 7890}},
        headers=auth(),
    )
    assert status == 400


def test_patch_config_port_conflict_409(server, tmp_path, monkeypatch):
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport-c"))
    config_file = tmp_path / "appsupport-c" / "config.json"
    monkeypatch.setattr("router.config.qioqio_config_file", lambda: config_file)
    state = build_state(tmp_path / "c")
    httpd = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(state))
    httpd.daemon_threads = True
    state.server_port = httpd.server_address[1]
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    try:
        blocker = socket.socket()
        blocker.bind(("127.0.0.1", 0))
        blocker.listen(1)
        busy = blocker.getsockname()[1]
        status, body, _ = req(
            httpd.server_address[1],
            "/api/config",
            method="PATCH",
            payload={"ports": {"gateway": busy}},
            headers=auth(),
        )
        assert status == 409
        assert body["error"] == "port_conflict"
        blocker.close()
    finally:
        httpd.shutdown()
        thread.join(timeout=3)
        httpd.server_close()


def test_launch_allowlist_blocks_unknown_executable(server):
    httpd, state = server
    state.config = QioqioConfig(launch_allowlist=["claude"])
    status, body, _ = req(
        httpd.server_address[1],
        "/api/launch",
        method="POST",
        payload={"executable": "/bin/echo", "args": ["hi"]},
        headers=auth(),
    )
    assert status == 403
    assert body["error"] == "launch_not_allowed"


def test_recovery_endpoint_reports_journal(server):
    httpd, state = server
    class _Journal:
        path = __import__("pathlib").Path("/tmp/none.json")

        @staticmethod
        def load():
            return {"version": 1, "phase": "services_only"}

        @staticmethod
        def is_stale():
            return False

    state.supervisor.journal = _Journal()
    status, body, _ = req(httpd.server_address[1], "/api/recovery", headers=auth())
    assert status == 200
    assert body["journal"]["phase"] == "services_only"
    assert body["stale"] is False
