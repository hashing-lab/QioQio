"""Stage-1 daemon lifecycle tests.

Two layers:
  * CLI level: `router.control start/status/stop/restart` against a real
    daemon subprocess using stub services (in-process TCP listeners, no
    mitmdump, no system proxy writes).
  * Supervisor level: services_only start, explicit takeover transaction
    (journal -> apply -> verify -> active -> rollback) and the restore
    failure policy that keeps the frontend alive, against a FakeManager.
"""

import json
import os
import socket
import threading
import time
import urllib.error
import urllib.request
from http.server import ThreadingHTTPServer

import pytest

from router import control
from router.orchestrator import RouterOptions, RouterSupervisor, SupervisorError
from router.recovery import RecoveryJournal
from router.system_proxy import ExternalProxyChange, Snapshot, SystemProxyError


def free_ports(n):
    socks = []
    ports = []
    for _ in range(n):
        sock = socket.socket()
        sock.bind(("127.0.0.1", 0))
        ports.append(sock.getsockname()[1])
        socks.append(sock)
    for sock in socks:
        sock.close()
    return ports


def token_path(runtime):
    # runtime_dir() appends "router" to AGENT_ROUTER_RUNTIME.
    return runtime / "router" / "state" / "control-api-token"


def get_json(port, path, token=None):
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, timeout=5) as response:
            return response.status, json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as exc:
        return exc.code, json.loads(exc.read() or b"{}")
    except (urllib.error.URLError, OSError):
        return 0, {}


@pytest.fixture()
def isolated(tmp_path, monkeypatch):
    runtime = tmp_path / "runtime"
    monkeypatch.setenv("AGENT_ROUTER_RUNTIME", str(runtime))
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    return runtime


def base_args(ports):
    return [
        "--proxy-port",
        str(ports[0]),
        "--mitm-port",
        str(ports[1]),
        "--gateway-port",
        str(ports[2]),
        "--control-port",
        str(ports[3]),
    ]


def test_start_status_stop_lifecycle(isolated, capsys):
    ports = free_ports(4)
    argv = ["start", "--stub-services", "--timeout", "30", *base_args(ports)]
    rc = control.main(argv)
    assert rc == 0, capsys.readouterr().out
    assert json.loads(capsys.readouterr().out.strip().splitlines()[-1])["event"] == "started"

    token = token_path(isolated).read_text(encoding="utf-8").strip()
    assert len(token) >= 32  # high-entropy capability token
    status, body = get_json(ports[3], "/api/status", token=token)
    assert status == 200
    runtime = body["runtime"]
    assert runtime["phase"] == "services_only"
    assert runtime["frontend"]["state"] == "ok"
    assert runtime["gateway"]["state"] == "ok"
    assert runtime["socks"]["state"] == "disabled"
    assert set(runtime) >= {
        "gateway",
        "frontend",
        "socks",
        "mitm",
        "systemProxy",
        "upstream",
        "internet",
        "watchdog",
        "phase",
    }

    # Duplicate start is refused (single instance) and reported, not spawned.
    rc = control.main(["start", "--timeout", "5", *base_args(ports)])
    assert rc == 0
    assert json.loads(capsys.readouterr().out.strip())["event"] == "already_running"

    # status subcommand
    rc = control.main(["status", *base_args(ports)])
    assert rc == 0
    assert json.loads(capsys.readouterr().out)["running"] is True

    rc = control.main(["stop", *base_args(ports)])
    assert rc == 0
    assert json.loads(capsys.readouterr().out.strip())["event"] == "stopped"
    status, _ = get_json(ports[3], "/api/health")
    assert status == 0  # daemon gone


def test_restart(isolated, capsys):
    ports = free_ports(4)
    rc = control.main(["start", "--stub-services", "--timeout", "30", *base_args(ports)])
    assert rc == 0, capsys.readouterr().out
    argv = ["restart", "--stub-services", "--timeout", "30", *base_args(ports)]
    rc = control.main(argv)
    assert rc == 0
    outs = capsys.readouterr().out
    assert '"event": "stopped"' in outs
    assert '"event": "started"' in outs
    rc = control.main(["stop", *base_args(ports)])
    assert rc == 0


def test_daemon_doctor(isolated, capsys):
    ports = free_ports(4)
    rc = control.main(["doctor", *base_args(ports)])
    out = capsys.readouterr().out
    report = json.loads(out)
    assert rc == 0, report
    check_ids = {item["id"] for item in report["checks"]}
    assert {
        "config_schema",
        "dependencies",
        "ports_free",
        "runtime_permissions",
        "single_instance",
        "recovery_journal",
    } <= check_ids
    assert report["ok"] is True


# -- supervisor-level tests (in-process, stub services, FakeManager) --------


class FakeProxyManager:
    def __init__(self, *, apply_fails=False, verify_ok=True, restore_fails=False, ours=True, foreign_change=False):
        self.apply_fails = apply_fails
        self.verify_ok = verify_ok
        self.restore_fails = restore_fails
        self.ours = ours
        # Stage 5: simulate a user/other-program change while we were applied.
        self.foreign_change = foreign_change
        self.applied = []
        self.restored = []
        self.dry_runs = []

    def snapshot(self):
        return Snapshot(captured_at="t", active={}, services=[])

    def select_services(self, mode="active"):
        return ["Wi-Fi"]

    def apply_takeover(self, host, port, services=None, service_mode="active", dry_run=False,
                       takeover_socks=False, socks_port=0, snapshot=None):
        if dry_run:
            self.dry_runs.append(list(services or []))
            return list(services or [])
        if self.apply_fails:
            raise SystemProxyError("apply failed")
        self.applied.append(list(services or []))

    def verify_active(self, host, port, socks_port=None):
        return {"ok": self.verify_ok}

    def restore(self, snapshot, expected_port=None, socks_port=None):
        if self.restore_fails:
            raise SystemProxyError("restore refused")
        self.restored.append(expected_port)

    def matches_snapshot(self, snapshot):
        return bool(self.restored)

    def matches_applied(self, host, port, socks_port=None):
        return not self.foreign_change

    def active(self):
        return {}

    def is_ours(self, port):
        return self.ours

    def external_change(self, port):
        return False


def make_supervisor(runtime, ports, manager):
    options = RouterOptions(
        listen_port=ports[0],
        mitm_port=ports[1],
        gateway_port=ports[2],
        control_port=ports[3],
        takeover=False,
        startup_probe=False,
        stub_services=True,
    )
    supervisor = RouterSupervisor(options)
    supervisor.manager = manager
    return supervisor


def test_services_only_start_and_explicit_takeover_transaction(isolated):
    ports = free_ports(4)
    manager = FakeProxyManager()
    supervisor = make_supervisor(isolated, ports, manager)
    state = supervisor.start()
    assert state["phase"] == "services_only"

    # dry-run preview has no side effects
    selected = supervisor.takeover_transaction(dry_run=True)
    assert selected == ["Wi-Fi"]
    assert manager.applied == []
    assert supervisor.journal.load() is None

    # real transaction: journal before apply, verified active after
    selected = supervisor.takeover_transaction()
    assert selected == ["Wi-Fi"]
    journal = supervisor.journal.load()
    assert journal["phase"] == "active"
    assert journal["snapshot"] is not None
    assert journal["selectedServices"] == ["Wi-Fi"]
    assert journal["expectedPort"] == ports[0]
    assert journal["gatewayPort"] == ports[2]
    assert manager.applied == [["Wi-Fi"]]

    runtime = supervisor.runtime_status()
    assert runtime["phase"] == "active"
    assert runtime["systemProxy"]["state"] == "ok"
    assert runtime["systemProxy"]["services"] == ["Wi-Fi"]

    result = supervisor.stop(restore=True)
    assert result["restored"] is True
    assert supervisor.journal.load()["phase"] == "restored"


def test_takeover_requires_running_services(isolated):
    ports = free_ports(4)
    supervisor = make_supervisor(isolated, ports, FakeProxyManager())
    with pytest.raises(SupervisorError, match="services must be running"):
        supervisor.takeover_transaction()


def test_takeover_apply_failure_marks_journal_failed(isolated):
    ports = free_ports(4)
    manager = FakeProxyManager(apply_fails=True)
    supervisor = make_supervisor(isolated, ports, manager)
    supervisor.start()
    with pytest.raises(SupervisorError, match="apply failed"):
        supervisor.takeover_transaction()
    journal = supervisor.journal.load()
    assert journal["phase"] == "failed"
    assert manager.restored == []  # nothing was applied, nothing to roll back
    supervisor.stop(restore=False)


def test_takeover_verify_failure_rolls_back(isolated):
    ports = free_ports(4)
    manager = FakeProxyManager(verify_ok=False)
    supervisor = make_supervisor(isolated, ports, manager)
    supervisor.start()
    with pytest.raises(SupervisorError, match="verification failed"):
        supervisor.takeover_transaction()
    journal = supervisor.journal.load()
    assert journal["phase"] == "failed"
    assert manager.applied == [["Wi-Fi"]]  # applied...
    assert manager.restored == [ports[0]]  # ...then rolled back


def test_stop_keeps_frontend_when_restore_fails_and_proxy_is_ours(isolated):
    ports = free_ports(4)
    manager = FakeProxyManager(restore_fails=True, ours=True)
    supervisor = make_supervisor(isolated, ports, manager)
    supervisor.start()
    supervisor.takeover_transaction()
    supervisor.snapshot = manager.snapshot()  # let stop() attempt a restore
    result = supervisor.stop(restore=True)
    assert result.get("restored") in (False, None)
    # Restore failed while the system proxy still points at our frontend:
    # the frontend must stay alive so the user keeps their network.
    assert "frontend" in supervisor.stub_servers
    assert "gateway" not in supervisor.stub_servers
    assert "mitm" not in supervisor.stub_servers
    supervisor.stub_servers["frontend"].stop()
    supervisor.stub_servers.pop("frontend")


def test_takeover_and_restore_endpoints_over_http(isolated):
    """POST /api/takeover (explicit user action) and POST /api/proxy/restore
    must work over the secured control API with the journal as rollback
    source."""
    ports = free_ports(4)
    manager = FakeProxyManager()
    supervisor = make_supervisor(isolated, ports, manager)
    supervisor.start()
    state = control.ApiState(
        supervisor,
        token="http-token-abc",
        server_port=ports[3],
    )
    httpd = ThreadingHTTPServer(("127.0.0.1", ports[3]), control.make_handler(state))
    httpd.daemon_threads = True
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    try:
        # dry run: preview only, no journal
        req = urllib.request.Request(
            f"http://127.0.0.1:{ports[3]}/api/takeover",
            data=json.dumps({"dryRun": True}).encode(),
            method="POST",
            headers={"Authorization": "Bearer http-token-abc", "Content-Type": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=5) as response:
            body = json.loads(response.read())
        assert body["dryRun"] is True
        assert body["services"] == ["Wi-Fi"]
        assert supervisor.journal.load() is None

        # real takeover: journal -> applied -> active
        req = urllib.request.Request(
            f"http://127.0.0.1:{ports[3]}/api/takeover",
            data=json.dumps({}).encode(),
            method="POST",
            headers={"Authorization": "Bearer http-token-abc", "Content-Type": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=5) as response:
            body = json.loads(response.read())
        assert body["phase"] == "active"
        assert body["systemProxy"]["state"] == "ok"
        assert supervisor.journal.load()["phase"] == "active"

        # restore over HTTP reuses stop(restore=True)
        req = urllib.request.Request(
            f"http://127.0.0.1:{ports[3]}/api/proxy/restore",
            data=json.dumps({}).encode(),
            method="POST",
            headers={"Authorization": "Bearer http-token-abc", "Content-Type": "application/json"},
        )
        with urllib.request.urlopen(req, timeout=10) as response:
            body = json.loads(response.read())
        assert body["restored"] is True
        assert supervisor.journal.load()["phase"] == "restored"
        assert manager.restored, "journal snapshot was used for the rollback"
    finally:
        httpd.shutdown()
        thread.join(timeout=3)
        httpd.server_close()
        # The stop above already stopped the stub listeners; clean up any
        # leftover from a failed assertion so other tests are not affected.
        for name, stub in list(supervisor.stub_servers.items()):
            stub.stop()
            supervisor.stub_servers.pop(name, None)


def test_stop_adopts_watchdog_restarted_children(isolated):
    """NET-1 (owner side): stop() must adopt a component the watchdog
    restarted (state file holds the newer live pid) instead of only popping
    the dead in-memory child — otherwise the restarted frontend survives as
    an orphan holding the service port."""
    import signal
    import subprocess
    import sys

    ports = free_ports(4)
    manager = FakeProxyManager()
    supervisor = make_supervisor(isolated, ports, manager)

    # A live "restarted" dummy frontend: binds the port, exits on byte 'Q'.
    script = (
        "import socket\n"
        "s = socket.socket()\n"
        "s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n"
        f"s.bind(('127.0.0.1', {ports[0]}))\n"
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
    argv = [sys.executable, "-I", "-c", script]
    proc = subprocess.Popen(argv, start_new_session=True)
    deadline = time.time() + 5
    while time.time() < deadline:
        sock = socket.socket()
        try:
            sock.settimeout(0.2)
            sock.connect(("127.0.0.1", ports[0]))
            sock.close()
            break
        except OSError:
            time.sleep(0.1)
    try:
        # In-memory child is the OLD (dead) pid; state file has the live one.
        from router.orchestrator import Child

        supervisor.children["frontend"] = Child(
            name="frontend", pid=999999999, owned=True, process=None
        )
        from router.config import router_state_file
        from router.recovery import process_started_at

        state_path = router_state_file()
        state_path.parent.mkdir(parents=True, exist_ok=True)
        state_path.write_text(
            json.dumps(
                {
                    "controlPid": os.getpid(),
                    "children": {
                        "frontend": {
                            "pid": proc.pid,
                            "owned": True,
                            "startTime": process_started_at(proc.pid),
                            "argv": argv,
                            "exitCode": None,
                        }
                    },
                }
            ),
            encoding="utf-8",
        )
        supervisor._adopt_restarted_children()
        adopted = supervisor.children["frontend"]
        assert adopted.pid == proc.pid
        # stop() now actually terminates the restarted component.
        supervisor._stop_child("frontend")
        deadline = time.time() + 5
        while time.time() < deadline:
            sock = socket.socket()
            try:
                sock.settimeout(0.2)
                sock.connect(("127.0.0.1", ports[0]))
                sock.close()
                time.sleep(0.1)
            except OSError:
                break
        else:
            # Port still accepting after the deadline: the orphan survived.
            proc.send_signal(signal.SIGTERM)
            proc.wait(timeout=5)
            raise AssertionError("stop() did not terminate the adopted frontend")
        proc.wait(timeout=5)
    finally:
        try:
            proc.wait(timeout=1)
        except subprocess.TimeoutExpired:
            proc.kill()
