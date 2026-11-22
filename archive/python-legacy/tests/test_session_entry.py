"""Stage 3 tests for the per-session dedicated proxy entry (task B) and the
attach-stdio CLI-wrapper launch path.

The launch tests use the real `router.frontend` subprocess and a real child
process, all on loopback with a fake internal MITM.  No real provider, no
system proxy, no certificate changes.
"""

from __future__ import annotations

import base64
import json
import os
import socket
import subprocess
import sys
import time
from contextlib import contextmanager
from pathlib import Path

import pytest

from router.config import QioqioConfig, PortsConfig, runtime_dir, save_qioqio_config
from router.frontend import FrontendConfig, FrontendRuntime, make_server
from router.launch import AgentLaunchManager, LaunchError, LaunchRequest

from tests.test_frontend_proxy import (
    FakeMitm,
    raw_echo_origin,
    read_http_head,
    start_server,
    stop_server,
)

ROOT = Path(__file__).resolve().parents[1]


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def basic_auth(user: str, secret: str) -> str:
    token = base64.b64encode(f"{user}:{secret}".encode()).decode("ascii")
    return f"Basic {token}"


@contextmanager
def isolated_manager(tmp_path, monkeypatch, *, pool_size=3):
    """Isolated runtime + product config with a small launch pool."""
    runtime = tmp_path / "runtime"
    monkeypatch.setenv("AGENT_ROUTER_RUNTIME", str(runtime))
    app_support = tmp_path / "appsupport"
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(app_support))
    low = free_port()
    config = QioqioConfig(
        ports=PortsConfig(launch_pool=(low, low + pool_size - 1), socks_enabled=False)
    )
    save_qioqio_config(config, app_support / "config.json")
    yield low, low + pool_size - 1


@contextmanager
def fake_router_state(mitm_port: int):
    """router.json state pointing the launch manager at the fake MITM."""
    base = runtime_dir()
    state_dir = base / "state"
    state_dir.mkdir(parents=True, exist_ok=True)
    (base / "internal-token").write_text("internal-test-token", encoding="utf-8")
    (base / "endpoints.json").write_text(
        json.dumps({"version": 1, "endpoints": []}), encoding="utf-8"
    )
    (base / "policy.json").write_text("{}", encoding="utf-8")
    (state_dir / "discovery.jsonl").touch()
    state = {
        "mitmPort": mitm_port,
        "tokenFile": str(base / "internal-token"),
        "registryFile": str(base / "endpoints.json"),
        "policyFile": str(base / "policy.json"),
        "upstream": "",
        "caCert": "",
    }
    (state_dir / "router.json").write_text(json.dumps(state), encoding="utf-8")
    yield state


ENV_PROBE = (
    "import json, os, sys\n"
    "keys = sys.argv[2:]\n"
    "out = {k: os.environ.get(k) for k in keys}\n"
    "open(sys.argv[1], 'w').write(json.dumps(out))\n"
)


def wait_for(predicate, timeout: float = 15.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.1)
    return None


def test_launch_uses_pool_skips_conflicts_and_injects_session_env(tmp_path, monkeypatch):
    with isolated_manager(tmp_path, monkeypatch) as (low, high):
        # Occupy the first pool port: the allocator must skip it and hand out
        # the next free pool port.
        blocker = socket.socket()
        blocker.bind(("127.0.0.1", low))
        blocker.listen(1)
        try:
            mitm = FakeMitm()
            thread = start_server(mitm)
            try:
                with fake_router_state(mitm.port):
                    manager = AgentLaunchManager(reap_orphans=False)
                    session = manager.launch(
                        LaunchRequest(
                            executable=sys.executable,
                            args=[
                                "-c",
                                ENV_PROBE,
                                str(tmp_path / "env.json"),
                                "HTTP_PROXY",
                                "HTTPS_PROXY",
                                "http_proxy",
                                "https_proxy",
                                "NO_PROXY",
                                "no_proxy",
                                "ALL_PROXY",
                                "QIOQIO_SESSION_SECRET",
                                "QIOQIO_SESSION_ID",
                            ],
                            name="probe-agent",
                        )
                    )
                    assert session["portSource"] == "pool"
                    assert session["proxyPort"] != low, "blocked pool port must be skipped"
                    assert low < session["proxyPort"] <= high
                    assert session["id"] == session["launchSessionId"]
                    assert session["executable"] == session["executablePath"]
                    assert session["source"] == "console_launch"
                    assert session["confidence"] == "authoritative"
                    assert session["attachStdio"] is False
                    secret = Path(session["secretFile"]).read_text(encoding="utf-8").strip()
                    assert secret
                    assert oct(os.stat(session["secretFile"]).st_mode & 0o777) == "0o600"
                    env = wait_for(
                        lambda: (tmp_path / "env.json").exists()
                        and json.loads((tmp_path / "env.json").read_text() or "{}")
                    )
                    assert env, "child never wrote its environment probe"
                    expected = (
                        f"http://qioqio-session:{secret}@127.0.0.1:{session['proxyPort']}"
                    )
                    assert env["HTTP_PROXY"] == expected
                    assert env["HTTPS_PROXY"] == expected
                    assert env["http_proxy"] == expected
                    assert env["https_proxy"] == expected
                    assert env["QIOQIO_SESSION_SECRET"] == secret
                    assert env["QIOQIO_SESSION_ID"] == session["launchSessionId"]
                    assert env["ALL_PROXY"] is None
                    entries = env["NO_PROXY"].split(",")
                    for required in ("localhost", "127.0.0.1", "::1"):
                        assert required in entries
                    assert env["no_proxy"] == env["NO_PROXY"]
                    # The session lives in the runtime registry, findable by port.
                    assert manager.session_for_port(session["proxyPort"]) is not None
                    # Lifecycle events exist for the session (task A: stream events).
                    types = [e["type"] for e in manager.recent_events(session["launchSessionId"])]
                    assert types[0] == "session.launched"
                    stopped = manager.stop(session["launchSessionId"])
                    assert stopped["status"] == "stopped"
                    assert stopped["stoppedAt"]
            finally:
                stop_server(mitm, thread)
        finally:
            blocker.close()


def test_attach_stdio_session_keeps_exit_code_and_no_redirect(tmp_path, monkeypatch):
    with isolated_manager(tmp_path, monkeypatch) as (_low, _high):
        mitm = FakeMitm()
        thread = start_server(mitm)
        try:
            with fake_router_state(mitm.port):
                manager = AgentLaunchManager(reap_orphans=False)
                session = manager.launch(
                    LaunchRequest(
                        executable=sys.executable,
                        args=["-c", "import sys; sys.exit(7)"],
                        attach_stdio=True,
                        source="cli_wrapper",
                        name="attached",
                    )
                )
                assert session["attachStdio"] is True
                assert session["stdoutLog"] is None
                assert session["source"] == "cli_wrapper"
                code = wait_for(
                    lambda: (manager.session(session["launchSessionId"]) or {}).get("exitCode")
                )
                assert code == 7, "attach mode must surface the child's real exit code"
        finally:
            stop_server(mitm, thread)


def test_launch_fails_explicitly_without_router(tmp_path, monkeypatch):
    runtime = tmp_path / "runtime"
    monkeypatch.setenv("AGENT_ROUTER_RUNTIME", str(runtime))
    manager = AgentLaunchManager(reap_orphans=False)
    with pytest.raises(LaunchError, match="router is not running"):
        manager.launch(LaunchRequest(executable=sys.executable, args=["-c", "pass"]))


def test_reap_orphans_terminates_leaked_frontend_and_marks_degraded(tmp_path, monkeypatch):
    monkeypatch.setenv("AGENT_ROUTER_RUNTIME", str(tmp_path / "runtime"))
    manager = AgentLaunchManager(reap_orphans=False)
    # 1) Session whose root is dead but whose dedicated frontend survived
    #    (its monitor thread died with a previous daemon life).
    dummy = subprocess.Popen(
        [
            sys.executable,
            "-c",
            "import time; time.sleep(30)",
            "router.frontend",
            "launch-orphan-1",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        manager.registry.add(
            {
                "launchSessionId": "launch-orphan-1",
                "rootPid": 99999999,
                "frontendPid": dummy.pid,
                "proxyPort": free_port(),
                "status": "running",
            }
        )
        # 2) Session with a live root (this pytest process) but dead frontend.
        manager.registry.add(
            {
                "launchSessionId": "launch-degraded-1",
                "rootPid": os.getpid(),
                "frontendPid": 99999998,
                "proxyPort": free_port(),
                "status": "running",
            }
        )
        reaped = manager.reap_orphans()
        assert "launch-orphan-1" in reaped
        deadline = time.time() + 5
        while dummy.poll() is None and time.time() < deadline:
            time.sleep(0.05)
        assert dummy.poll() is not None, "orphan frontend was not terminated"
        record = manager.session("launch-orphan-1")
        assert record["status"] == "exited"
        assert record.get("reaped") is True
        degraded = manager.session("launch-degraded-1")
        assert degraded["status"] == "running"
        assert degraded.get("frontendAlive") is False
        events = manager.recent_events("launch-degraded-1")
        assert any(event["type"] == "session.degraded" for event in events)
    finally:
        if dummy.poll() is None:
            dummy.kill()


def runtime_records(runtime) -> list[dict]:
    path = Path(runtime.config.log_file)
    if not path.exists():
        return []
    return [
        json.loads(line)
        for line in path.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]


def test_session_secret_enforcement_on_dedicated_entry(tmp_path):
    """Frontend-level checks: verified / absent / invalid credentials."""
    from tests.test_frontend_proxy import make_config

    secret = "session-secret-abc"
    secret_file = tmp_path / "rt" / "launch" / "s1" / "session-secret"
    secret_file.parent.mkdir(parents=True, exist_ok=True)
    secret_file.write_text(secret + "\n", encoding="utf-8")
    session = {
        "launchSessionId": "launch-s1",
        "name": "codex",
        "executablePath": "/opt/agents/codex",
        "rootPid": 999,
        "processStartTime": 77.0,
        "status": "running",
        "source": "console_launch",
    }

    def harness_with(secret_file_value: str):
        config: FrontendConfig = make_config(
            tmp_path,
            launch_sessions=[session],
            launch_session_id="launch-s1",
            session_secret_file=secret_file_value,
        )
        runtime = FrontendRuntime(config)
        server = make_server(runtime)
        port = server.server_address[1]
        runtime.config.listen_port = port
        thread = start_server(server)
        return runtime, server, thread, port

    with raw_echo_origin() as origin:
        authority = f"127.0.0.1:{origin.port}"

        def connect(fe_port: int, proxy_authorization: str | None):
            sock = socket.create_connection(("127.0.0.1", fe_port), timeout=5)
            sock.settimeout(5)
            lines = [f"CONNECT {authority} HTTP/1.1", f"Host: {authority}"]
            if proxy_authorization:
                lines.append(f"Proxy-Authorization: {proxy_authorization}")
            sock.sendall(("\r\n".join(lines) + "\r\n\r\n").encode())
            head, _rest = read_http_head(sock)
            return sock, head

        runtime, server, thread, port = harness_with(str(secret_file))
        try:
            # Verified credential keeps authoritative attribution.
            sock, head = connect(port, basic_auth("qioqio-session", secret))
            assert b" 200 " in head, head
            sock.close()
            # Bearer form also verifies.
            sock, head = connect(port, f"Bearer {secret}")
            assert b" 200 " in head
            sock.close()
            # Missing credential still works but is downgraded to best_effort.
            sock, head = connect(port, None)
            assert b" 200 " in head
            sock.close()
            # Wrong credential is refused with 407.
            sock, head = connect(port, basic_auth("qioqio-session", "wrong"))
            assert b" 407 " in head, head
            sock.close()
            time.sleep(0.3)
            decisions = [r for r in runtime_records(runtime) if r.get("event") == "decision"]
            auth_by_confidence = {r["session_auth"]: r["confidence"] for r in decisions}
            assert auth_by_confidence.get("verified") == "authoritative"
            assert auth_by_confidence.get("absent") == "best_effort"
            rejected = [
                r for r in runtime_records(runtime) if r.get("event") == "session_auth_rejected"
            ]
            assert rejected, "wrong credential must be logged as rejected"
        finally:
            stop_server(server, thread)

    # Legacy entries without a secret keep the previous behavior.
    runtime2, server2, thread2, port2 = harness_with("")
    try:
        with raw_echo_origin() as origin:
            sock = socket.create_connection(("127.0.0.1", port2), timeout=5)
            sock.settimeout(5)
            sock.sendall(
                f"CONNECT 127.0.0.1:{origin.port} HTTP/1.1\r\nHost: x\r\n\r\n".encode()
            )
            head, _rest = read_http_head(sock)
            assert b" 200 " in head
            sock.close()
        time.sleep(0.2)
        decisions = [r for r in runtime_records(runtime2) if r.get("event") == "decision"]
        assert decisions[-1]["session_auth"] == "unconfigured"
        assert decisions[-1]["confidence"] == "authoritative"
    finally:
        stop_server(server2, thread2)
