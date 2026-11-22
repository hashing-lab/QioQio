"""Stage-5 productization tests for the System Proxy Manager.

Fake SystemConfiguration adapter only (stage-5 §F: "仅用 fake SystemConfiguration
adapter 和 isolated local proxy 测试") — nothing here touches real macOS settings.

Covers:
  * effective (SCDynamicStoreCopyProxies) vs persistent per-service config in
    snapshots — HTTP/HTTPS/SOCKS/PAC URL/WPAD/ExceptionsList/service state;
  * PAC/WPAD refusal on the effective dictionary AND on selected services;
  * per-service atomic apply with partial-failure rollback;
  * SOCKS takeover as part of the same transaction (and refusal without a
    listening SOCKS port);
  * verify_active / matches_applied ("current == lastAppliedSnapshot");
  * restore refusing foreign changes including on SOCKS;
  * supervisor-level: takeover transaction journaling socks, stop() conflict
    flow, and the three explicit conflict resolutions (keep-user / retake /
    restore-backup).
"""

from __future__ import annotations

import copy
import json
import struct
from pathlib import Path

import pytest

from router.orchestrator import RouterOptions, RouterSupervisor, SupervisorError
from router.recovery import RecoveryJournal
from router.system_proxy import (
    ExternalProxyChange,
    Snapshot,
    SystemProxyError,
    SystemProxyManager,
)


# -- fake SystemConfiguration adapter -----------------------------------------


class FakeSCBackend:
    """In-memory SystemConfiguration: effective dict + per-service configs.

    Runner failures can be injected per networksetup verb or per call ordinal
    to exercise partial-apply rollback.
    """

    def __init__(self, services: int = 2):
        self.active = {
            "HTTPEnable": 0,
            "HTTPSEnable": 0,
            "SOCKSEnable": 0,
            "ProxyAutoConfigEnable": 0,
            "ProxyAutoDiscoveryEnable": 0,
            "ExceptionsList": ["*.local"],
        }
        self.services = [
            {
                "name": name,
                "serviceId": f"svc-{index}",
                "device": f"en{index}",
                "enabled": True,
                "protocolEnabled": True,
                "config": {},
            }
            for index, name in enumerate(["Wi-Fi", "Ethernet"][:services])
        ]
        self.calls: list[list[str]] = []
        # {"-setwebproxy": 1} → fail on the 2nd call of that verb
        self.fail_verb_on: dict[str, int] = {}
        self.verb_counts: dict[str, int] = {}

    # -- snapshot loader ----------------------------------------------------

    def loader(self) -> dict:
        return {
            "capturedAt": "2026-11-21T00:00:00Z",
            "active": copy.deepcopy(self.active),
            "services": copy.deepcopy(self.services),
        }

    # -- networksetup runner --------------------------------------------------

    def runner(self, args) -> str:
        args = list(args)
        command = args[1] if len(args) > 1 else ""
        service = args[2] if len(args) > 2 else ""
        if command == "-listallnetworkservices":
            return "\n".join(item["name"] for item in self.services)
        if command == "-listnetworkserviceorder":
            return "\n".join(
                f"({i + 1}) {item['name']}\n(Hardware Port: X, Device: {item['device']})"
                for i, item in enumerate(self.services)
            )
        self.calls.append(args)
        count = self.verb_counts.get(command, 0) + 1
        self.verb_counts[command] = count
        if count == self.fail_verb_on.get(command):
            raise SystemProxyError(f"networksetup {command} failed (injected)")
        self._apply(command, service, args)
        return ""

    def _service(self, name: str) -> dict | None:
        for item in self.services:
            if item["name"] == name:
                return item
        return None

    def _apply(self, command: str, service: str, args: list[str]) -> None:
        item = self._service(service)
        if command == "-setwebproxy":
            values = {"HTTPEnable": 1, "HTTPProxy": args[3], "HTTPPort": int(args[4])}
            self.active.update(values)
            if item:
                item["config"].update(values)
        elif command == "-setsecurewebproxy":
            values = {"HTTPSEnable": 1, "HTTPSProxy": args[3], "HTTPSPort": int(args[4])}
            self.active.update(values)
            if item:
                item["config"].update(values)
        elif command == "-setsocksfirewallproxy":
            values = {"SOCKSEnable": 1, "SOCKSProxy": args[3], "SOCKSPort": int(args[4])}
            self.active.update(values)
            if item:
                item["config"].update(values)
        elif command == "-setwebproxystate":
            value = 1 if args[3] == "on" else 0
            self.active["HTTPEnable"] = value
            if item:
                item["config"]["HTTPEnable"] = value
        elif command == "-setsecurewebproxystate":
            value = 1 if args[3] == "on" else 0
            self.active["HTTPSEnable"] = value
            if item:
                item["config"]["HTTPSEnable"] = value
        elif command == "-setsocksfirewallproxystate":
            value = 1 if args[3] == "on" else 0
            self.active["SOCKSEnable"] = value
            if item:
                item["config"]["SOCKSEnable"] = value
        elif command == "-setautoproxyurl":
            self.active["ProxyAutoConfigEnable"] = 1
            self.active["ProxyAutoConfigURLString"] = args[3]
            if item:
                item["config"]["ProxyAutoConfigEnable"] = 1
                item["config"]["ProxyAutoConfigURLString"] = args[3]
        elif command == "-setautoproxystate":
            value = 1 if args[3] == "on" else 0
            self.active["ProxyAutoConfigEnable"] = value
            if item:
                item["config"]["ProxyAutoConfigEnable"] = value
        elif command == "-setproxyautodiscovery":
            value = 1 if args[3] == "on" else 0
            self.active["ProxyAutoDiscoveryEnable"] = value
            if item:
                item["config"]["ProxyAutoDiscoveryEnable"] = value
        elif command == "-setproxybypassdomains":
            domains = args[3:]
            if item:
                item["config"]["ExceptionsList"] = domains
            self.active["ExceptionsList"] = domains

    def manager(self) -> SystemProxyManager:
        return SystemProxyManager(runner=self.runner, snapshot_loader=self.loader)


# -- snapshot: effective vs per-service ---------------------------------------


def test_snapshot_distinguishes_effective_and_service_config():
    backend = FakeSCBackend()
    backend.active["HTTPProxy"] = "127.0.0.1"
    backend.active["HTTPPort"] = 18080
    backend.active["HTTPEnable"] = 1
    backend.services[1]["config"] = {
        "HTTPEnable": 1,
        "HTTPProxy": "10.0.0.2",
        "HTTPPort": 8888,
        "SOCKSEnable": 1,
        "SOCKSProxy": "10.0.0.2",
        "SOCKSPort": 7890,
        "ProxyAutoConfigEnable": 0,
        "ExceptionsList": ["*.internal"],
    }
    manager = backend.manager()
    snapshot = manager.snapshot()
    # Effective proxy dictionary (what apps actually use).
    assert snapshot.active["HTTPPort"] == 18080
    # Persistent per-service configuration, kept apart from the effective view.
    wifi = snapshot.service("Wi-Fi")
    ethernet = snapshot.service("Ethernet")
    assert wifi["config"] == {}
    assert ethernet["config"]["HTTPPort"] == 8888
    assert ethernet["serviceId"] == "svc-1"
    assert ethernet["device"] == "en1"
    assert ethernet["enabled"] is True
    # SOCKS / PAC / WPAD / ExceptionsList are part of every snapshot.
    assert ethernet["config"]["SOCKSPort"] == 7890
    assert ethernet["config"]["ProxyAutoConfigEnable"] == 0
    assert ethernet["config"]["ExceptionsList"] == ["*.internal"]
    assert snapshot.to_dict()["services"][1]["config"]["SOCKSProxy"] == "10.0.0.2"


# -- PAC/WPAD refusal ---------------------------------------------------------


def test_takeover_refuses_pac_on_effective_dictionary():
    backend = FakeSCBackend()
    backend.active["ProxyAutoConfigEnable"] = 1
    backend.active["ProxyAutoConfigURLString"] = "http://pac.example/wpad.dat"
    manager = backend.manager()
    with pytest.raises(SystemProxyError, match="PAC"):
        manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    assert backend.calls == [], "refusal must never write"


def test_takeover_refuses_wpad_autodiscovery_on_selected_service():
    backend = FakeSCBackend()
    backend.services[0]["config"]["ProxyAutoDiscoveryEnable"] = 1
    manager = backend.manager()
    with pytest.raises(SystemProxyError, match="Wi-Fi"):
        manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    assert backend.calls == []


def test_takeover_preserves_pac_and_bypass_keys_when_not_active():
    """A configured-but-disabled PAC/WPAD stays exactly as it was."""
    backend = FakeSCBackend()
    backend.services[0]["config"] = {
        "ProxyAutoConfigEnable": 0,
        "ProxyAutoConfigURLString": "",
        "ProxyAutoDiscoveryEnable": 0,
        "ExceptionsList": ["*.local"],
    }
    manager = backend.manager()
    manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    pac_writes = [c for c in backend.calls if "autoproxy" in c[1] or "autodiscovery" in c[1] or "bypassdomains" in c[1]]
    assert pac_writes == [], "takeover must not touch PAC/WPAD/bypass settings"


# -- per-service atomic apply + partial rollback ------------------------------


def test_partial_apply_rolls_back_applied_services():
    backend = FakeSCBackend(services=2)
    # Fail the HTTPS write of the SECOND selected service.
    backend.fail_verb_on["-setsecurewebproxy"] = 2
    manager = backend.manager()
    snapshot = manager.snapshot()
    with pytest.raises(SystemProxyError, match="injected"):
        manager.apply_takeover(
            "127.0.0.1", 18080, services=["Wi-Fi", "Ethernet"], snapshot=snapshot
        )
    # Wi-Fi was applied first, so it must have been rolled back to disabled.
    wifi = backend._service("Wi-Fi")
    assert wifi["config"].get("HTTPEnable") in (0, None)
    assert backend.active.get("HTTPEnable") in (0, None)
    # Rollback writes happened (state off calls recorded).
    assert any("state" in c[1] for c in backend.calls)


def test_takeover_socks_requires_listening_port():
    backend = FakeSCBackend()
    manager = backend.manager()
    with pytest.raises(SystemProxyError, match="SOCKS"):
        manager.apply_takeover(
            "127.0.0.1", 18080, services=["Wi-Fi"], takeover_socks=True, socks_port=0
        )
    assert backend.calls == []


def test_takeover_socks_sets_http_https_and_socks():
    backend = FakeSCBackend()
    manager = backend.manager()
    manager.apply_takeover(
        "127.0.0.1", 18080, services=["Wi-Fi"], takeover_socks=True, socks_port=18083
    )
    assert backend.active["HTTPPort"] == 18080
    assert backend.active["HTTPSPort"] == 18080
    assert backend.active["SOCKSEnable"] == 1
    assert backend.active["SOCKSPort"] == 18083
    service = backend._service("Wi-Fi")["config"]
    assert service["SOCKSPort"] == 18083
    verification = manager.verify_active("127.0.0.1", 18080, socks_port=18083)
    assert verification["ok"] is True
    assert verification["checks"] == {"http": True, "https": True, "socks": True}


def test_verify_active_without_socks_keeps_two_checks():
    backend = FakeSCBackend()
    manager = backend.manager()
    manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    verification = manager.verify_active("127.0.0.1", 18080)
    assert verification["ok"] is True
    assert set(verification["checks"]) == {"http", "https"}


# -- matches_applied: current == lastAppliedSnapshot --------------------------


def test_matches_applied_true_right_after_takeover():
    backend = FakeSCBackend()
    manager = backend.manager()
    manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    assert manager.matches_applied("127.0.0.1", 18080) is True


def test_matches_applied_false_when_user_changed_port():
    backend = FakeSCBackend()
    manager = backend.manager()
    manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    backend.active.update(HTTPPort=7890, HTTPProxy="127.0.0.1")
    assert manager.matches_applied("127.0.0.1", 18080) is False


def test_matches_applied_false_when_user_disabled_proxy():
    backend = FakeSCBackend()
    manager = backend.manager()
    manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    backend.active["HTTPEnable"] = 0
    backend.active["HTTPSEnable"] = 0
    assert manager.matches_applied("127.0.0.1", 18080) is False


def test_matches_applied_false_when_pac_enabled_after_takeover():
    backend = FakeSCBackend()
    manager = backend.manager()
    manager.apply_takeover("127.0.0.1", 18080, services=["Wi-Fi"])
    backend.active["ProxyAutoConfigEnable"] = 1
    assert manager.matches_applied("127.0.0.1", 18080) is False


def test_matches_applied_checks_socks_when_taken_over():
    backend = FakeSCBackend()
    manager = backend.manager()
    manager.apply_takeover(
        "127.0.0.1", 18080, services=["Wi-Fi"], takeover_socks=True, socks_port=18083
    )
    assert manager.matches_applied("127.0.0.1", 18080, socks_port=18083) is True
    # Clash takes the SOCKS entry back but leaves HTTP/HTTPS alone.
    backend.active.update(SOCKSProxy="127.0.0.1", SOCKSPort=7890)
    assert manager.matches_applied("127.0.0.1", 18080, socks_port=18083) is False


# -- restore guards ------------------------------------------------------------


def test_restore_refuses_foreign_socks_change():
    backend = FakeSCBackend()
    manager = backend.manager()
    snapshot = manager.snapshot()
    manager.apply_takeover(
        "127.0.0.1", 18080, services=["Wi-Fi"], takeover_socks=True, socks_port=18083
    )
    # Another program moved SOCKS while HTTP/HTTPS still point at us.
    backend.active.update(SOCKSProxy="127.0.0.1", SOCKSPort=7890)
    with pytest.raises(ExternalProxyChange, match="SOCKS"):
        manager.restore(snapshot, expected_port=18080, socks_port=18083)


def test_restore_round_trip_with_socks():
    backend = FakeSCBackend()
    backend.services[0]["config"] = {
        "HTTPEnable": 0,
        "HTTPSEnable": 0,
        "SOCKSEnable": 1,
        "SOCKSProxy": "127.0.0.1",
        "SOCKSPort": 7890,
    }
    manager = backend.manager()
    snapshot = manager.snapshot()
    manager.apply_takeover(
        "127.0.0.1", 18080, services=["Wi-Fi"], takeover_socks=True, socks_port=18083
    )
    manager.restore(snapshot, expected_port=18080, socks_port=18083)
    assert backend.active["SOCKSPort"] == 7890
    assert backend.active["HTTPEnable"] == 0
    assert backend.active["HTTPSEnable"] == 0


# -- supervisor-level: transaction, conflict flow, three options ---------------


class RecordingProxyManager:
    """Fake manager recording every call for supervisor-level assertions."""

    def __init__(self, *, apply_fails=False, verify_ok=True, foreign_change=False):
        self.apply_fails = apply_fails
        self.verify_ok = verify_ok
        self.foreign_change = foreign_change
        self.applied: list[dict] = []
        self.restored: list[dict] = []
        self.verified: list[dict] = []

    def snapshot(self):
        return Snapshot(captured_at="t", active={}, services=[{"name": "Wi-Fi", "config": {}}])

    def select_services(self, mode="active"):
        return ["Wi-Fi"]

    def apply_takeover(self, host, port, services=None, service_mode="active", dry_run=False,
                       takeover_socks=False, socks_port=0, snapshot=None):
        if dry_run:
            return list(services or [])
        if self.apply_fails:
            raise SystemProxyError("apply failed")
        self.applied.append(
            {
                "host": host,
                "port": port,
                "services": list(services or []),
                "takeover_socks": takeover_socks,
                "socks_port": socks_port,
            }
        )

    def verify_active(self, host, port, socks_port=None):
        self.verified.append({"host": host, "port": port, "socks_port": socks_port})
        return {"ok": self.verify_ok}

    def restore(self, snapshot, expected_port=None, socks_port=None):
        if self.foreign_change and expected_port is not None:
            raise ExternalProxyChange("foreign change")
        self.restored.append({"expected_port": expected_port, "socks_port": socks_port})

    def matches_snapshot(self, snapshot):
        return bool(self.restored)

    def matches_applied(self, host, port, socks_port=None):
        return not self.foreign_change

    def active(self):
        return {}

    def is_ours(self, port):
        return not self.foreign_change

    def external_change(self, port):
        return self.foreign_change


def make_supervisor(runtime, manager, *, socks_enabled=False):
    import socket as _socket

    ports = []
    for _ in range(5):
        sock = _socket.socket()
        sock.bind(("127.0.0.1", 0))
        ports.append(sock.getsockname()[1])
        sock.close()
    options = RouterOptions(
        listen_port=ports[0],
        mitm_port=ports[1],
        gateway_port=ports[2],
        control_port=ports[3],
        socks_port=ports[4],
        socks_enabled=socks_enabled,
        takeover=False,
        startup_probe=False,
        stub_services=True,
    )
    supervisor = RouterSupervisor(options)
    supervisor.manager = manager
    return supervisor


@pytest.fixture()
def isolated(tmp_path, monkeypatch):
    runtime = tmp_path / "runtime"
    monkeypatch.setenv("AGENT_ROUTER_RUNTIME", str(runtime))
    monkeypatch.setenv("QIOQIO_APP_SUPPORT", str(tmp_path / "appsupport"))
    return runtime


def test_takeover_transaction_with_socks_journals_and_verifies(isolated):
    manager = RecordingProxyManager()
    supervisor = make_supervisor(isolated, manager, socks_enabled=True)
    supervisor.start()
    selected = supervisor.takeover_transaction(socks=True)
    assert selected == ["Wi-Fi"]
    assert manager.applied[0]["takeover_socks"] is True
    assert manager.applied[0]["socks_port"] == supervisor.options.socks_port
    assert manager.verified[0]["socks_port"] == supervisor.options.socks_port
    journal = supervisor.journal.load()
    assert journal["phase"] == "active"
    assert journal["socksTakenOver"] is True
    assert journal["socksPort"] == supervisor.options.socks_port
    supervisor.stop(restore=False)


def test_takeover_transaction_refuses_socks_without_frontend(isolated):
    manager = RecordingProxyManager()
    supervisor = make_supervisor(isolated, manager, socks_enabled=False)
    supervisor.start()
    with pytest.raises(SupervisorError, match="SOCKS5 frontend"):
        supervisor.takeover_transaction(socks=True)
    assert manager.applied == []
    journal = supervisor.journal.load()
    assert journal is None
    supervisor.stop(restore=False)


def test_stop_restores_only_while_current_equals_last_applied(isolated):
    manager = RecordingProxyManager()
    supervisor = make_supervisor(isolated, manager, socks_enabled=True)
    supervisor.start()
    supervisor.takeover_transaction(socks=True)
    state = supervisor.stop()
    assert state.get("restored") is True
    assert manager.restored, "matching lastApplied must auto-restore"
    assert manager.restored[0]["socks_port"] == supervisor.options.socks_port


def test_stop_with_foreign_change_enters_conflict_and_never_restores(isolated):
    manager = RecordingProxyManager(foreign_change=True)
    supervisor = make_supervisor(isolated, manager)
    supervisor.start()
    supervisor.takeover_transaction()
    state = supervisor.stop()
    assert state.get("conflict") is True
    assert manager.restored == [], "foreign change must never be overwritten"
    assert supervisor.journal.load()["phase"] == "external_change"


def test_resolve_conflict_keep_user(isolated):
    manager = RecordingProxyManager(foreign_change=True)
    supervisor = make_supervisor(isolated, manager)
    supervisor.start()
    supervisor.takeover_transaction()
    # Simulate the user/Clash taking over while we were active.
    supervisor.journal.update("external_change", detectedAt=1.0)
    result = supervisor.resolve_conflict("keep-user")
    assert result["resolution"] == "keep-user"
    assert manager.restored == []
    assert supervisor.journal.load()["resolution"] == "keep_user"
    supervisor.stop(restore=False)


def test_resolve_conflict_retake_reapplies_on_new_snapshot(isolated):
    manager = RecordingProxyManager()
    supervisor = make_supervisor(isolated, manager)
    supervisor.start()
    supervisor.takeover_transaction()
    supervisor.journal.update("external_change", detectedAt=1.0)
    result = supervisor.resolve_conflict("retake")
    assert result["resolution"] == "retake"
    assert len(manager.applied) == 2, "retake applies a fresh transaction"
    assert supervisor.journal.load()["phase"] == "active"
    supervisor.stop(restore=False)


def test_resolve_conflict_restore_backup_requires_confirm(isolated):
    manager = RecordingProxyManager(foreign_change=True)
    supervisor = make_supervisor(isolated, manager)
    supervisor.start()
    supervisor.takeover_transaction()
    supervisor.journal.update("external_change", detectedAt=1.0)
    with pytest.raises(SupervisorError, match="confirm"):
        supervisor.resolve_conflict("restore-backup")
    result = supervisor.resolve_conflict("restore-backup", confirm=True)
    assert result["restored"] is True
    assert manager.restored, "confirmed restore-backup writes the old backup"
    assert manager.restored[0]["expected_port"] is None
    assert supervisor.journal.load()["phase"] == "restored"


def test_resolve_conflict_unknown_action_raises(isolated):
    manager = RecordingProxyManager()
    supervisor = make_supervisor(isolated, manager)
    with pytest.raises(ValueError, match="unknown conflict action"):
        supervisor.resolve_conflict("nuke")


def test_resolve_conflict_keep_user_without_change_fails(isolated):
    manager = RecordingProxyManager()
    supervisor = make_supervisor(isolated, manager)
    supervisor.start()
    supervisor.takeover_transaction()
    with pytest.raises(SupervisorError, match="no external proxy change"):
        supervisor.resolve_conflict("keep-user")
    supervisor.stop(restore=False)


# -- daemon wiring: socksEnabled starts the SOCKS5 listener ---------------------


def test_runtime_status_reports_socks_enabled(isolated):
    import socket as _socket

    ports = []
    for _ in range(4):
        sock = _socket.socket()
        sock.bind(("127.0.0.1", 0))
        ports.append(sock.getsockname()[1])
        sock.close()
    socks_port = free_socks_port(ports)
    manager = RecordingProxyManager()
    supervisor = make_supervisor(isolated, manager, socks_enabled=False)
    supervisor.options.socks_port = socks_port
    supervisor.start()
    assert supervisor.runtime_status()["socks"]["state"] == "disabled"
    supervisor.stop(restore=False)

    supervisor2 = make_supervisor(isolated, manager, socks_enabled=True)
    supervisor2.options.socks_port = socks_port
    supervisor2.start()
    runtime = supervisor2.runtime_status()
    assert runtime["socks"]["state"] == "ok"
    assert runtime["socks"]["port"] == socks_port
    assert supervisor2._child_alive("socks")
    supervisor2.stop(restore=False)
    assert not supervisor2._child_alive("socks")


def free_socks_port(used):
    import socket as _socket

    while True:
        sock = _socket.socket()
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
        sock.close()
        if port not in used:
            return port


def test_daemon_cli_enable_socks_starts_listener(isolated, capsys):
    """`control start --stub-services --enable-socks` serves /api/status with
    runtime.socks.state=ok (full CLI -> serve -> supervisor wiring)."""
    import socket as _socket

    from router import control

    ports = []
    for _ in range(4):
        sock = _socket.socket()
        sock.bind(("127.0.0.1", 0))
        ports.append(sock.getsockname()[1])
        sock.close()
    socks_port = free_socks_port(ports)
    argv = [
        "start",
        "--stub-services",
        "--timeout",
        "30",
        "--proxy-port",
        str(ports[0]),
        "--mitm-port",
        str(ports[1]),
        "--gateway-port",
        str(ports[2]),
        "--control-port",
        str(ports[3]),
        "--socks-port",
        str(socks_port),
        "--enable-socks",
    ]
    rc = control.main(argv)
    assert rc == 0, capsys.readouterr().out
    token = (isolated / "router" / "state" / "control-api-token").read_text(encoding="utf-8").strip()
    status, body = _get_json(ports[3], "/api/status", token)
    assert status == 200
    runtime = body["runtime"]
    assert runtime["socks"]["state"] == "ok"
    assert runtime["socks"]["port"] == socks_port
    rc = control.main(
        [
            "stop",
            "--proxy-port",
            str(ports[0]),
            "--mitm-port",
            str(ports[1]),
            "--gateway-port",
            str(ports[2]),
            "--control-port",
            str(ports[3]),
        ]
    )
    assert rc == 0


def _get_json(port, path, token):
    import urllib.error
    import urllib.request

    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}")
    req.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, timeout=5) as response:
            return response.status, json.loads(response.read() or b"{}")
    except (urllib.error.HTTPError, urllib.error.URLError, OSError):
        return 0, {}


# -- real subprocess smoke: router.socks5 end-to-end on loopback -----------------


def test_socks5_subprocess_smoke(isolated, tmp_path):
    """Spawn `python -m router.socks5` as a real subprocess, drive a CONNECT
    through it to a local echo origin, then SIGTERM it (stage-5 §C e2e)."""
    import os
    import signal
    import socket as _socket
    import subprocess
    import sys
    import threading
    import time

    from router.config import ROOT

    def recv_all(sock, count):
        data = b""
        while len(data) < count:
            chunk = sock.recv(count - len(data))
            if not chunk:
                raise OSError("EOF")
            data += chunk
        return data

    # echo origin
    origin = _socket.socket()
    origin.bind(("127.0.0.1", 0))
    origin.listen(4)
    origin_port = origin.getsockname()[1]

    def _echo():
        while True:
            try:
                conn, _ = origin.accept()
            except OSError:
                return
            conn.sendall(conn.recv(65536))
            conn.close()

    threading.Thread(target=_echo, daemon=True).start()

    config_dir = tmp_path / "cfg"
    config_dir.mkdir()
    runtime = Path(os.environ["AGENT_ROUTER_RUNTIME"])
    (runtime / "router" / "state").mkdir(parents=True, exist_ok=True)
    (runtime / "router" / "state" / "internal-token").write_text("smoke-token", encoding="utf-8")
    (config_dir / "endpoints.json").write_text(json.dumps({"endpoints": [], "version": 1}), encoding="utf-8")
    (config_dir / "policy.json").write_text("{}", encoding="utf-8")

    env = os.environ.copy()
    env["AGENT_ROUTER_ENDPOINTS"] = str(config_dir / "endpoints.json")
    env["AGENT_ROUTER_POLICY"] = str(config_dir / "policy.json")
    socks_port = free_socks_port([origin_port])
    argv = [
        sys.executable,
        "-m",
        "router.socks5",
        "--listen-port",
        str(socks_port),
        "--mitm-port",
        str(free_socks_port([origin_port, socks_port])),
        "--upstream",
        "",
        "--token-file",
        str(runtime / "router" / "state" / "internal-token"),
        "--registry",
        str(config_dir / "endpoints.json"),
        "--policy",
        str(config_dir / "policy.json"),
        "--log",
        str(tmp_path / "socks.jsonl"),
        "--discovery",
        str(tmp_path / "discovery.jsonl"),
    ]
    process = subprocess.Popen(
        argv,
        cwd=str(ROOT),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        deadline = time.time() + 10
        ready = False
        while time.time() < deadline and process.poll() is None:
            probe = _socket.socket()
            probe.settimeout(0.3)
            try:
                probe.connect(("127.0.0.1", socks_port))
                ready = True
            except OSError:
                time.sleep(0.1)
            finally:
                probe.close()
            if ready:
                break
        assert ready, (
            "socks5 subprocess did not start listening; output: "
            + (process.stdout.read() if process.poll() is not None else "")
        )

        client = _socket.create_connection(("127.0.0.1", socks_port), timeout=5)
        client.settimeout(5)
        client.sendall(bytes([0x05, 0x01, 0x00]))
        assert recv_all(client, 2) == b"\x05\x00"
        name = b"localhost"
        client.sendall(
            bytes([0x05, 0x01, 0x00, 0x03, len(name)]) + name + struct.pack("!H", origin_port)
        )
        reply = recv_all(client, 4)
        assert reply[1] == 0x00, f"CONNECT through real subprocess failed: {reply.hex()}"
        recv_all(client, 6)  # BND.ADDR + PORT
        payload = b"real-subprocess"
        client.sendall(payload)
        assert recv_all(client, len(payload)) == payload
        client.close()
    finally:
        process.send_signal(signal.SIGTERM)
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
        origin.close()
