import json
import os
import socket
import threading
import time

import pytest

from router.config import save_qioqio_config, PortsConfig, QioqioConfig
from router.launch import (
    DEFAULT_LAUNCH_POOL,
    LaunchError,
    LaunchEventLog,
    LaunchPoolExhausted,
    LaunchRegistry,
    LaunchRequest,
    AgentLaunchManager,
    allocate_launch_port,
    build_child_env,
    merge_no_proxy,
    proxy_url,
    redact_args,
)


def test_redact_sensitive_args():
    args = [
        "--model",
        "gpt-5",
        "--api-key",
        "sk-secret",
        "--token=abc",
        "-H",
        "Authorization: Bearer x",
    ]
    redacted = redact_args(args)
    assert "sk-secret" not in redacted
    assert "abc" not in redacted
    assert "Authorization: Bearer x" not in redacted
    assert "--model" in redacted


def test_registry_add_update_and_dead_pid(tmp_path):
    registry = LaunchRegistry(tmp_path / "launch.json")
    registry.add(
        {
            "launchSessionId": "launch-1",
            "rootPid": os.getpid(),
            "status": "running",
        }
    )
    assert registry.get("launch-1")["status"] == "running"
    registry.update("launch-1", status="exited", exitCode=0)
    assert registry.get("launch-1")["exitCode"] == 0

    registry.add(
        {
            "launchSessionId": "launch-dead",
            "rootPid": 999999,
            "status": "running",
        }
    )
    assert registry.get("launch-dead")["status"] == "exited"


# -- stage 3: controlled launch pool ------------------------------------------


def test_allocate_launch_port_prefers_pool_in_order():
    with socket.socket() as blocker:
        blocker.bind(("127.0.0.1", 0))
        blocked = blocker.getsockname()[1]
        low, high = blocked, blocked + 4
        # The blocked port is skipped; the first bindable pool port wins.
        port, source = allocate_launch_port((low, high), allow_ephemeral_fallback=False)
        assert source == "pool"
        assert port != blocked
        assert low <= port <= high


def test_allocate_launch_port_ephemeral_fallback_is_flagged():
    with socket.socket() as first, socket.socket() as second:
        first.bind(("127.0.0.1", 0))
        second.bind(("127.0.0.1", 0))
        a, b = first.getsockname()[1], second.getsockname()[1]
        first.listen(1)
        second.listen(1)
        low, high = min(a, b), max(a, b)
        port, source = allocate_launch_port((low, high), allow_ephemeral_fallback=True)
        assert source == "ephemeral"
        assert not (low <= port <= high)


def test_allocate_launch_port_exhausted_raises_when_fallback_disabled():
    with socket.socket() as blocker:
        blocker.bind(("127.0.0.1", 0))
        port = blocker.getsockname()[1]
        blocker.listen(1)
        with pytest.raises(LaunchPoolExhausted):
            allocate_launch_port((port, port), allow_ephemeral_fallback=False)


def test_manager_reads_pool_from_product_config(tmp_path, monkeypatch):
    app_support = tmp_path / "appsupport"
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(app_support))
    with socket.socket() as blocker:
        blocker.bind(("127.0.0.1", 0))
        blocked = blocker.getsockname()[1]
        blocker.listen(1)
        config = QioqioConfig(ports=PortsConfig(launch_pool=(blocked, blocked + 2)))
        save_qioqio_config(config, app_support / "config.json")
        manager = AgentLaunchManager(reap_orphans=False)
        assert manager.pool == (blocked, blocked + 2)


# -- stage 3: NO_PROXY merge & environment injection (task C) ------------------


def test_merge_no_proxy_keeps_user_entries_and_dedupes():
    merged = merge_no_proxy(
        "localhost, .internal.example.com,127.0.0.1",
        "127.0.0.1,::1",
        "localhost,127.0.0.1,::1",
    )
    entries = merged.split(",")
    assert entries == ["localhost", ".internal.example.com", "127.0.0.1", "::1"]


def test_build_child_env_injects_proxy_both_cases_no_all_proxy_default():
    env = build_child_env(
        {"PATH": "/usr/bin"},
        "http://127.0.0.1:18100",
    )
    assert env["HTTP_PROXY"] == env["HTTPS_PROXY"] == "http://127.0.0.1:18100"
    assert env["http_proxy"] == env["https_proxy"] == "http://127.0.0.1:18100"
    assert "ALL_PROXY" not in env and "all_proxy" not in env
    assert env["NO_PROXY"] == env["no_proxy"] == "localhost,127.0.0.1,::1"


def test_build_child_env_preserves_user_no_proxy():
    env = build_child_env(
        {
            "NO_PROXY": "proxy-internal.corp,10.0.0.0/8",
            "no_proxy": "localhost,legacy.lower",
        },
        "http://127.0.0.1:18100",
    )
    entries = env["NO_PROXY"].split(",")
    # User entries survive verbatim and first; loopback guards are appended.
    assert entries[:3] == ["proxy-internal.corp", "10.0.0.0/8", "localhost"]
    assert "legacy.lower" in entries
    for required in ("localhost", "127.0.0.1", "::1"):
        assert required in entries
    assert env["no_proxy"] == env["NO_PROXY"]


def test_build_child_env_all_proxy_opt_in_and_session_marker():
    env = build_child_env({}, "http://127.0.0.1:18100", all_proxy=True, session_id="launch-1")
    assert env["ALL_PROXY"] == "http://127.0.0.1:18100"
    assert env["all_proxy"] == "http://127.0.0.1:18100"
    assert env["AGENT_ROUTER_LAUNCH_SESSION_ID"] == "launch-1"
    assert env["QIOQIO_SESSION_ID"] == "launch-1"


def test_build_child_env_tls_trust_only_added_never_disabled():
    env = build_child_env({}, "http://127.0.0.1:18100", ca_cert="/ca/rootCA.pem")
    assert env["SSL_CERT_FILE"] == "/ca/rootCA.pem"
    assert env["NODE_EXTRA_CA_CERTS"] == "/ca/rootCA.pem"
    assert env["REQUESTS_CA_BUNDLE"] == "/ca/rootCA.pem"
    # No variable ever tells a client to skip verification.
    for key in env:
        joined = f"{key}={env[key]}"
        assert "DISABLE" not in joined.upper()
        assert "VERIFY" not in joined.upper() or "EXTRA" in key


def test_proxy_url_carries_session_secret_as_userinfo():
    assert proxy_url(18100) == "http://127.0.0.1:18100"
    assert (
        proxy_url(18100, "s3cret")
        == "http://qioqio-session:s3cret@127.0.0.1:18100"
    )


# -- stage 3: lifecycle events -------------------------------------------------


def test_launch_event_log_records_filters_and_notifies():
    log = LaunchEventLog()
    seen: list[dict] = []
    unsubscribe = log.subscribe(seen.append)
    first = log.record("session.launched", "launch-a", proxyPort=1)
    log.record("session.exited", "launch-b", exitCode=0)
    unsubscribe()
    log.record("session.stopped", "launch-a")
    assert [event["type"] for event in seen] == ["session.launched", "session.exited"]
    assert first["source"] == "launch"
    assert first["observation"] == "observed"
    assert first["launchSessionId"] == "launch-a"
    ids = [event["id"] for event in log.recent("launch-a")]
    assert len(ids) == 2 and ids[0] != ids[1]
    assert log.recent("launch-a")[0]["type"] == "session.launched"
