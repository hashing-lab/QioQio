import json
import socket
import threading
import urllib.error
import urllib.request

import pytest

from router.control import ApiState, make_handler
from router.discovery import DiscoveryStore
from router.endpoints import EndpointRegistry, DEFAULT_DATA
from router.policy import AppIdentity, BypassPolicy

from http.server import ThreadingHTTPServer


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


@pytest.fixture()
def api(tmp_path, monkeypatch):
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    monkeypatch.setattr("router.config.qioqio_config_file", lambda: tmp_path / "appsupport" / "config.json")
    discovery = DiscoveryStore(tmp_path / "discovery.jsonl")
    registry = EndpointRegistry(data=DEFAULT_DATA)
    policy = BypassPolicy(data={}, overrides_path=tmp_path / "overrides.json")
    state = ApiState(
        StubSupervisor(discovery, registry, policy),
        token="test-capability-token",
        rate_limit_per_minute=10000,
    )
    server = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(state))
    server.daemon_threads = True
    state.server_port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    port = server.server_address[1]
    yield port, discovery, policy
    server.shutdown()
    thread.join(timeout=3)
    server.server_close()


def request(port, path, method="GET", payload=None, token="test-capability-token"):
    data = json.dumps(payload).encode() if payload is not None else None
    headers = {}
    if data:
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}",
        data=data,
        method=method,
        headers=headers,
    )
    try:
        with urllib.request.urlopen(req, timeout=5) as response:
            return response.status, json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read() or b"{}")


def test_health_and_endpoints(api):
    port, _, _ = api
    status, body = request(port, "/api/health")
    assert status == 200
    assert body["status"] == "ok"
    status, body = request(port, "/api/endpoints")
    assert status == 200
    assert any(item["id"] == "openai-responses" for item in body["endpoints"])


def test_discovery_and_policy_patch(api):
    port, discovery, policy = api
    app = AppIdentity(
        name="Python Agent",
        executable="/opt/agent.py",
        signing_identifier="com.example.agent",
        source="socket_attribution",
        confidence="best_effort",
    )
    discovery.observe(app, host="api.openai.com")
    status, body = request(port, "/api/discovery")
    assert status == 200
    app_id = body["applications"][0]["applicationId"]
    status, body = request(port, f"/api/applications/{app_id}", "PATCH", {"policy": "bypass_llm"})
    assert status == 200
    assert body["application"]["policy"] == "bypass_llm"
    assert policy.application_policy(app) == "bypass_llm"


def test_invalid_policy_and_endpoints(api):
    port, _, _ = api
    status, _ = request(port, "/api/applications/missing", "PATCH", {"policy": "bypass_llm"})
    assert status == 404
    status, _ = request(port, "/api/endpoints", "PUT", {"endpoints": []})
    assert status == 400
