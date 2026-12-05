"""Stage-1 watchdog fault-policy and journal recovery tests.

Watchdog cycles are driven through ``Watchdog._check_once()`` so no signal
handlers or infinite loops are needed.  All manager interactions use fakes;
no real system proxy is touched.
"""

import json
import os
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

from router.recovery import RecoveryJournal, Watchdog, pid_alive, recover_journal
from router.system_proxy import Snapshot

import pytest

ROOT = Path(__file__).resolve().parents[1]


@pytest.fixture(autouse=True)
def isolated_runtime(tmp_path, monkeypatch):
    """Watchdog logs and spawned component logs go to an isolated runtime."""
    monkeypatch.setenv("AGENT_ROUTER_RUNTIME", str(tmp_path / "runtime"))


def make_snapshot():
    return Snapshot(
        captured_at="2026-11-21T00:00:00Z",
        active={
            "HTTPEnable": 1,
            "HTTPProxy": "127.0.0.1",
            "HTTPPort": 7890,
            "HTTPSEnable": 1,
            "HTTPSProxy": "127.0.0.1",
            "HTTPSPort": 7890,
        },
        services=[
            {
                "name": "Wi-Fi",
                "serviceId": "wifi-id",
                "device": "en0",
                "enabled": True,
                "config": {
                    "HTTPEnable": 1,
                    "HTTPProxy": "127.0.0.1",
                    "HTTPPort": 7890,
                    "HTTPSEnable": 1,
                    "HTTPSProxy": "127.0.0.1",
                    "HTTPSPort": 7890,
                },
            }
        ],
    )


class FakeManager:
    def __init__(self, *, ours=True, external=False):
        self.ours = ours
        self.external = external
        self.restored = []
        self.restored_snapshots = []

    def is_ours(self, port):
        return self.ours

    def external_change(self, port):
        return self.external

    def restore(self, snapshot, expected_port=None):
        self.restored.append(expected_port)
        self.restored_snapshots.append(snapshot)

    def matches_snapshot(self, snapshot):
        return bool(self.restored)

    def active(self):
        return {}


def begin_journal(tmp_path, *, owner_pid, phase="active", port=18080):
    journal = RecoveryJournal(tmp_path / "recovery.json")
    payload = journal.begin(
        make_snapshot(),
        expected_port=port,
        listen_host="127.0.0.1",
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        upstream="",
        selected_services=["Wi-Fi"],
        owner_pid=owner_pid,
    )
    if phase != "prepared":
        journal.update(phase)
    return journal


def open_stub_port():
    sock = socket.socket()
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind(("127.0.0.1", 0))
    sock.listen(4)
    return sock, sock.getsockname()[1]


def closed_port():
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


def listener_argv(port: int) -> list[str]:
    """A dummy component: binds the port, tolerates probe connections (no
    payload), and exits only when a connection sends the byte 'Q'."""
    script = (
        "import socket\n"
        "s = socket.socket()\n"
        "s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n"
        f"s.bind(('127.0.0.1', {port}))\n"
        "s.listen(8)\n"
        "running = True\n"
        "while running:\n"
        "    try:\n"
        "        conn, _ = s.accept()\n"
        "    except OSError:\n"
        "        break\n"
        "    conn.settimeout(0.5)\n"
        "    try:\n"
        "        data = conn.recv(1)\n"
        "    except OSError:\n"
        "        data = b''\n"
        "    conn.close()\n"
        "    if data == b'Q':\n"
        "        running = False\n"
        "s.close()\n"
    )
    return [sys.executable, "-I", "-c", script]


def write_state(tmp_path, children):
    state = tmp_path / "router.json"
    state.write_text(json.dumps({"children": children}), encoding="utf-8")
    return state


def kill_listener_on(port: int) -> None:
    """Ask the dummy component to exit (probe connections keep it alive)."""
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=2) as conn:
            conn.sendall(b"Q")
    except OSError:
        pass


def make_watchdog(
    tmp_path,
    journal,
    manager,
    *,
    frontend_port,
    gateway_port=None,
    state_file=None,
    owner_pid=None,
):
    return Watchdog(
        journal,
        owner_pid=owner_pid if owner_pid is not None else os.getpid(),
        frontend_port=frontend_port,
        upstream="",
        interval=0.2,
        restore_on_upstream_failure=True,
        manager=manager,
        gateway_port=gateway_port,
        state_file=state_file or (tmp_path / "router.json"),
        max_frontend_restarts=1,
        restart_cooldown=0.0,
        restart_wait=6.0,
    )


def test_gateway_crash_is_restarted_without_touching_proxy(tmp_path):
    journal = begin_journal(tmp_path, owner_pid=os.getpid())
    frontend_sock, frontend_port = open_stub_port()
    gateway_port = closed_port()
    state = write_state(
        tmp_path,
        {"gateway": {"argv": listener_argv(gateway_port)}},
    )
    manager = FakeManager(ours=True)
    watchdog = make_watchdog(
        tmp_path, journal, manager,
        frontend_port=frontend_port,
        gateway_port=gateway_port,
        state_file=state,
    )
    try:
        decision = watchdog._check_once()
        assert decision == "restarted"
        deadline = time.time() + 6
        while time.time() < deadline and not watchdog._port_open(gateway_port):
            time.sleep(0.1)
        assert watchdog._port_open(gateway_port), "gateway was not restarted"
        assert manager.restored == [], "proxy must not be touched for a gateway crash"
        assert journal.load()["phase"] == "active"
    finally:
        kill_listener_on(gateway_port)
        frontend_sock.close()


def test_frontend_crash_is_restarted_first(tmp_path):
    gateway_sock, gateway_port = open_stub_port()
    frontend_port = closed_port()
    journal = begin_journal(tmp_path, owner_pid=os.getpid(), port=frontend_port)
    argv = listener_argv(frontend_port)
    state = write_state(tmp_path, {"frontend": {"argv": argv}})
    manager = FakeManager(ours=True)
    watchdog = make_watchdog(
        tmp_path, journal, manager,
        frontend_port=frontend_port,
        gateway_port=gateway_port,
        state_file=state,
    )
    try:
        decision = watchdog._check_once()
        assert decision == "restarted"
        assert manager.restored == [], "a single frontend crash must not restore yet"
        assert journal.load()["phase"] == "active"
        # Terminate the restarted dummy component; the next cycle finds the
        # frontend down again, exhausts the restart budget and restores.
        kill_listener_on(frontend_port)
        deadline = time.time() + 6
        while time.time() < deadline and watchdog._port_open(frontend_port):
            time.sleep(0.1)
        decision = watchdog._check_once()
        assert decision == "restored"
        assert manager.restored == [frontend_port]
        assert journal.load()["phase"] == "restored"
    finally:
        gateway_sock.close()


def test_frontend_persistent_failure_without_argv_restores(tmp_path):
    frontend_port = closed_port()
    journal = begin_journal(tmp_path, owner_pid=os.getpid(), port=frontend_port)
    # No usable argv recorded -> restart impossible -> restore immediately.
    state = write_state(tmp_path, {"frontend": {"argv": ["__stub__", "frontend"]}})
    manager = FakeManager(ours=True)
    watchdog = make_watchdog(
        tmp_path, journal, manager,
        frontend_port=frontend_port,
        state_file=state,
    )
    decision = watchdog._check_once()
    assert decision == "restored"
    assert manager.restored == [frontend_port]
    assert journal.load()["phase"] == "restored"


def test_external_change_yields_ownership(tmp_path):
    journal = begin_journal(tmp_path, owner_pid=os.getpid())
    frontend_sock, frontend_port = open_stub_port()
    manager = FakeManager(ours=False, external=True)
    watchdog = make_watchdog(tmp_path, journal, manager, frontend_port=frontend_port)
    try:
        decision = watchdog._check_once()
        assert decision == "exit"
        payload = journal.load()
        assert payload["phase"] == "external_change"
        assert manager.restored == []
    finally:
        frontend_sock.close()


def test_owner_exit_triggers_restore(tmp_path):
    frontend_sock, frontend_port = open_stub_port()
    journal = begin_journal(tmp_path, owner_pid=999999, phase="active", port=frontend_port)
    manager = FakeManager(ours=True)
    watchdog = make_watchdog(
        tmp_path, journal, manager, frontend_port=frontend_port, owner_pid=999999
    )
    try:
        decision = watchdog._check_once()
        assert decision == "restored"
        assert manager.restored == [frontend_port]
        assert journal.load()["phase"] == "restored"
    finally:
        frontend_sock.close()


def test_upstream_failures_restore_after_three_cycles(tmp_path):
    frontend_sock, frontend_port = open_stub_port()
    journal = begin_journal(tmp_path, owner_pid=os.getpid(), port=frontend_port)
    manager = FakeManager(ours=True)
    watchdog = Watchdog(
        journal,
        owner_pid=os.getpid(),
        frontend_port=frontend_port,
        upstream="http://127.0.0.1:1",  # closed port
        interval=0.2,
        restore_on_upstream_failure=True,
        manager=manager,
        state_file=tmp_path / "router.json",
        restart_cooldown=0.0,
    )
    try:
        assert watchdog._check_once() == "ok"
        assert watchdog._check_once() == "ok"
        assert watchdog._check_once() == "restored"
        assert manager.restored == [frontend_port]
        assert journal.load()["phase"] == "restored"
    finally:
        frontend_sock.close()


def test_sigkilled_owner_is_detected_and_prepared_journal_is_safe(tmp_path):
    """SIGKILL simulation: a journal left in `prepared` by a SIGKILLed owner
    must be detected as stale and closed out without touching the proxy."""
    script = "import time\ntime.sleep(30)\n"
    proc = subprocess.Popen([sys.executable, "-I", "-c", script])
    time.sleep(0.3)
    journal = begin_journal(tmp_path, owner_pid=proc.pid, phase="prepared")
    assert journal.is_stale() is False
    proc.kill()
    proc.wait(timeout=10)
    assert journal.is_stale() is True
    manager = FakeManager(ours=False)
    result = recover_journal(journal, manager, force=True, probe=False)
    assert result["recovered"] is True
    assert result["reason"] == "nothing_to_restore"
    assert manager.restored == []
    assert journal.load()["phase"] == "restored"


def test_recover_reports_network_dimensions_separately(tmp_path):
    """recover_journal must report proxy/upstream/internet separately."""
    journal = begin_journal(tmp_path, owner_pid=999999, phase="applied")
    manager = FakeManager(ours=True)
    result = recover_journal(journal, manager, force=True, probe=False)
    assert result["recovered"] is True
    assert "proxyRestored" in result
    assert "upstreamReachable" in result
    assert "internetReachable" in result
    assert result["proxyRestored"] is True


def test_restarted_component_pid_is_recorded_for_cleanup(tmp_path):
    """NET-1: a watchdog-restarted component must be recorded in the state
    file so the owner's stop() and the watchdog's own cleanup can reap it —
    otherwise the new pid survives as an orphan holding the service port."""
    frontend_sock, frontend_port = open_stub_port()
    gateway_port = closed_port()
    journal = begin_journal(tmp_path, owner_pid=os.getpid(), port=frontend_port)
    # cleanup_recorded_children reads the canonical router_state_file(); the
    # watchdog must be pointed at the same document, as in production.
    from router.config import router_state_file

    state = router_state_file()
    state.parent.mkdir(parents=True, exist_ok=True)
    state.write_text(
        json.dumps(
            {
                "controlPid": os.getpid(),
                "children": {
                    "frontend": {"argv": ["__stub__", "frontend"]},
                    "gateway": {"argv": listener_argv(gateway_port)},
                },
            }
        ),
        encoding="utf-8",
    )
    manager = FakeManager(ours=True)
    watchdog = make_watchdog(
        tmp_path, journal, manager,
        frontend_port=frontend_port,
        gateway_port=gateway_port,
        state_file=state,
    )
    recorded_pid = 0
    try:
        decision = watchdog._check_once()
        assert decision == "restarted"
        deadline = time.time() + 6
        while time.time() < deadline and not watchdog._port_open(gateway_port):
            time.sleep(0.1)
        assert watchdog._port_open(gateway_port)
        recorded = json.loads(state.read_text(encoding="utf-8"))
        child = (recorded.get("children") or {}).get("gateway") or {}
        recorded_pid = int(child.get("pid") or 0)
        assert recorded_pid > 0, "restarted gateway pid missing from the state file"
        assert recorded_pid != os.getpid()
        assert pid_alive(recorded_pid)
        assert isinstance(child.get("startTime"), float)
        # The owner-exit cleanup path must now see (and stop) the new pid.
        from router.recovery import cleanup_recorded_children

        # controlPid must match the owner for cleanup to engage — mirror the
        # supervisor's state document shape.
        doc = json.loads(state.read_text(encoding="utf-8"))
        doc["controlPid"] = os.getpid()
        state.write_text(json.dumps(doc), encoding="utf-8")
        cleanup_recorded_children(os.getpid())
        # The real harm is the orphan holding the port; the process itself may
        # linger briefly as a zombie because its spawner (this test process)
        # has not wait()ed — production spawners exit and init reaps them.
        deadline = time.time() + 6
        while time.time() < deadline and watchdog._port_open(gateway_port):
            time.sleep(0.1)
        assert not watchdog._port_open(gateway_port), (
            "cleanup_recorded_children did not reap the restarted gateway"
        )
    finally:
        if recorded_pid and pid_alive(recorded_pid):
            try:
                os.kill(recorded_pid, signal.SIGTERM)
            except OSError:
                pass
        frontend_sock.close()


def test_supervisor_recovers_self_pointing_proxy_before_upstream_resolution(tmp_path):
    """NET-3: when a previous life crashed with the system proxy still pointed
    at this router, startup must roll the journal back (stale owner) instead
    of refusing to start with a spurious proxy loop.  A live owner is left
    alone (InstanceLock already handles that case)."""
    from router.orchestrator import RouterOptions, RouterSupervisor

    frontend_port = closed_port()
    options = RouterOptions(
        listen_port=frontend_port,
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        takeover=False,
        stub_services=True,
    )
    supervisor = RouterSupervisor(options)

    class SelfPointingManager(FakeManager):
        def active(self):
            return {"HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": frontend_port}

    manager = SelfPointingManager(ours=True)
    supervisor.manager = manager

    journal = RecoveryJournal(tmp_path / "recovery.json")
    journal.begin(
        make_snapshot(),
        expected_port=frontend_port,
        listen_host="127.0.0.1",
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        upstream="",
        selected_services=["Wi-Fi"],
        owner_pid=999999,  # dead owner → stale
    )
    journal.update("applied")
    supervisor.journal = journal
    supervisor._recover_self_proxy_loop()
    assert journal.load()["phase"] == "restored"
    assert manager.restored, "self-pointing proxy must be rolled back"

    # A live owner is untouched (the lock refuses a second daemon anyway).
    journal.begin(
        make_snapshot(),
        expected_port=frontend_port,
        listen_host="127.0.0.1",
        mitm_port=18081,
        gateway_port=8787,
        control_port=18082,
        upstream="",
        selected_services=["Wi-Fi"],
        owner_pid=os.getpid(),
    )
    journal.update("applied")
    manager.restored.clear()
    supervisor._recover_self_proxy_loop()
    assert journal.load()["phase"] == "applied"
    assert manager.restored == []

    # A proxy pointing somewhere else is never touched either.
    class ForeignManager(SelfPointingManager):
        def active(self):
            return {"HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": 9999}

    supervisor.manager = ForeignManager(ours=True)
    supervisor._recover_self_proxy_loop()
    assert journal.load()["phase"] == "applied"
    assert manager.restored == []
