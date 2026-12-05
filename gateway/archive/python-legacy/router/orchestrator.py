"""System Proxy takeover supervisor.

The control process is the long-lived owner: it starts the gateway, internal
mitmproxy, frontend and watchdog, applies the system proxy, and restores on
SIGTERM.  A separate watchdog restores the snapshot if this process dies.
"""

from __future__ import annotations

import json
import os
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from router.config import (
    ROOT,
    PortsConfig,
    QioqioConfig,
    atomic_write_json,
    control_token_file,
    daemon_lock_file,
    ensure_runtime,
    internal_token_file,
    load_qioqio_config,
    log_path,
    policy_file,
    endpoints_file,
    read_json,
    router_state_file,
    runtime_dir,
)
from router.discovery import DiscoveryStore
from router.endpoints import EndpointRegistry
from router.health import check_network, gateway_health, http_probe, tcp_check
from router.model_selection import models_file
from router.policy import BypassPolicy
from router.recovery import (
    RecoveryJournal,
    pid_alive,
    process_started_at,
    recover_journal,
    snapshot_from_dict,
)
from router.system_proxy import ExternalProxyChange, SystemProxyError, SystemProxyManager


class SupervisorError(RuntimeError):
    pass


class InstanceBusyError(SupervisorError):
    """Another live daemon instance already holds the lock."""

    def __init__(self, info: dict[str, Any]):
        super().__init__(f"daemon already running (pid {info.get('pid')})")
        self.info = info


class InstanceLock:
    """Single-instance guard backed by flock + PID/start-time audit.

    flock is released by the OS even when the holder is SIGKILLed, so a dead
    instance never wedges startup.  The recorded PID is advisory metadata, not
    the identity: liveness comes from the lock itself.
    """

    def __init__(self, path: str | Path | None = None):
        self.path = Path(path) if path else daemon_lock_file()
        self._fd: int | None = None

    def _open(self) -> int:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        return os.open(str(self.path), os.O_RDWR | os.O_CREAT, 0o600)

    def acquire(self) -> dict[str, Any]:
        import fcntl

        fd = self._open()
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            os.close(fd)
            info = self.holder() or {}
            raise InstanceBusyError(info) from None
        os.truncate(fd, 0)
        info = {
            "pid": os.getpid(),
            "startedAtEpoch": time.time(),
            "processStartedAt": process_started_at(os.getpid()),
            "acquiredAt": time.time(),
        }
        os.write(fd, (json.dumps(info) + "\n").encode("utf-8"))
        os.fsync(fd)
        self._fd = fd
        return info

    def release(self) -> None:
        import fcntl

        if self._fd is None:
            return
        try:
            fcntl.flock(self._fd, fcntl.LOCK_UN)
        finally:
            os.close(self._fd)
            self._fd = None

    def holder(self) -> dict[str, Any] | None:
        """Return the live holder info, or None when the lock is free."""
        import fcntl

        fd = self._open()
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(fd, fcntl.LOCK_UN)
            return None
        except OSError:
            pass
        finally:
            os.close(fd)
        return read_json(self.path, None) if isinstance(read_json(self.path, None), dict) else None


def ports_from_options(options: "RouterOptions") -> dict[str, Any]:
    return PortsConfig(
        frontend=options.listen_port,
        mitm=options.mitm_port,
        gateway=options.gateway_port,
        control=options.control_port,
    ).to_dict()


@dataclass
class RouterOptions:
    listen_host: str = "127.0.0.1"
    listen_port: int = 18080
    mitm_port: int = 18081
    gateway_port: int = 8787
    control_port: int = 18082
    socks_port: int = 18083
    socks_enabled: bool = False
    takeover_socks: bool = False
    upstream: str = "auto"
    service_mode: str = "active"
    tool_mode: str = "off"
    delay: float = 0.02
    takeover: bool = True
    startup_probe: bool = True
    # Test affordance: replace real child processes with in-process TCP
    # listeners so daemon lifecycle tests never require mitmdump.
    stub_services: bool = False

    @classmethod
    def from_config(cls, config: QioqioConfig, **overrides: Any) -> "RouterOptions":
        ports = config.ports
        values: dict[str, Any] = {
            "listen_port": ports.frontend,
            "mitm_port": ports.mitm,
            "gateway_port": ports.gateway,
            "control_port": ports.control,
            "socks_port": ports.socks,
            "socks_enabled": ports.socks_enabled,
            "upstream": ports.upstream,
        }
        values.update(overrides)
        return cls(**values)


@dataclass
class Child:
    name: str
    pid: int
    owned: bool = True
    log: str = ""
    start_time: float | None = None
    process: subprocess.Popen | None = None
    argv: list[str] = field(default_factory=list)
    exit_code: int | None = None


class _StubListener:
    """Minimal TCP listener used instead of real child processes in tests."""

    def __init__(self, name: str, port: int):
        self.name = name
        self.port = port
        self.stop_event = threading.Event()
        self.socket = socket.socket()
        self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.socket.bind(("127.0.0.1", port))
        self.socket.listen(8)
        self.socket.settimeout(0.2)
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    def _serve(self) -> None:
        while not self.stop_event.is_set():
            try:
                conn, _ = self.socket.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            try:
                conn.close()
            except OSError:
                pass

    def stop(self) -> None:
        self.stop_event.set()
        try:
            self.socket.close()
        except OSError:
            pass
        self.thread.join(timeout=2)

    def alive(self) -> bool:
        return not self.stop_event.is_set() and self.thread.is_alive()


class RouterSupervisor:
    def __init__(self, options: RouterOptions):
        self.options = options
        self.runtime = ensure_runtime()
        self.state_file = router_state_file()
        self.journal = RecoveryJournal()
        self.manager = SystemProxyManager()
        self.children: dict[str, Child] = {}
        self.stub_servers: dict[str, _StubListener] = {}
        self.snapshot = None
        self.upstream = ""
        self.token = ""
        self.ca_cert = self.runtime / "mitmproxy" / "mitmproxy-ca-cert.pem"
        self.registry = EndpointRegistry(endpoints_file())
        self.policy = BypassPolicy(policy_file())
        self.discovery = DiscoveryStore()
        self.config: QioqioConfig | None = None
        self._started = False

    # -- helpers ---------------------------------------------------------

    def _log(self, name: str, record: dict[str, Any]) -> None:
        path = log_path(name)
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("a", encoding="utf-8") as handle:
                handle.write(json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n")
                handle.flush()
        except OSError:
            pass

    def _port_free(self, port: int) -> bool:
        sock = socket.socket()
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            sock.bind(("127.0.0.1", port))
            return True
        except OSError:
            return False
        finally:
            sock.close()

    def _child_alive(self, name: str) -> bool:
        child = self.children.get(name)
        if child is None:
            return False
        stub = self.stub_servers.get(name)
        if stub is not None:
            return stub.alive()
        if child.process is not None:
            return child.process.poll() is None
        return pid_alive(child.pid)

    def _free_stub_port(self) -> int:
        sock = socket.socket()
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
        sock.close()
        return port

    def _wait_port(self, port: int, timeout: float, process: subprocess.Popen | None = None) -> bool:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if process is not None and process.poll() is not None:
                return False
            if tcp_check("127.0.0.1", port, 0.5):
                return True
            time.sleep(0.1)
        return False

    def _spawn(self, name: str, argv: list[str], *, env: dict[str, str] | None = None) -> subprocess.Popen:
        log_file = log_path(name + ".log")
        log_file.parent.mkdir(parents=True, exist_ok=True)
        handle = log_file.open("a", encoding="utf-8")
        process = subprocess.Popen(
            argv,
            cwd=str(ROOT),
            env=env or os.environ.copy(),
            stdout=handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
            text=True,
        )
        from router.process_info import process_start_time

        self.children[name] = Child(
            name=name,
            pid=process.pid,
            log=str(log_file),
            start_time=process_start_time(process.pid),
            process=process,
            argv=list(argv),
        )
        return process

    def _start_stub(self, name: str, port: int) -> None:
        self.stub_servers[name] = _StubListener(name, port)
        self.children[name] = Child(
            name=name,
            pid=os.getpid(),
            owned=True,
            log="",
            start_time=time.time(),
            process=None,
            argv=["__stub__", name, str(port)],
        )

    def _stop_child(self, name: str, timeout: float = 5.0) -> None:
        stub = self.stub_servers.pop(name, None)
        if stub is not None:
            stub.stop()
            child = self.children.pop(name, None)
            if child is not None:
                child.exit_code = 0
            return
        child = self.children.get(name)
        if not child or not child.owned:
            return
        proc = child.process
        if proc is not None and proc.poll() is not None:
            self.children.pop(name, None)
            return
        if proc is None and not pid_alive(child.pid):
            self.children.pop(name, None)
            return
        try:
            os.killpg(os.getpgid(child.pid), signal.SIGTERM)
        except OSError:
            try:
                os.kill(child.pid, signal.SIGTERM)
            except OSError:
                pass
        if proc is not None:
            try:
                proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(os.getpgid(child.pid), signal.SIGKILL)
                except OSError:
                    pass
                try:
                    proc.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    pass
            child.exit_code = proc.returncode
        else:
            deadline = time.time() + timeout
            while time.time() < deadline and pid_alive(child.pid):
                time.sleep(0.1)
        self.children.pop(name, None)

    # -- lifecycle -------------------------------------------------------

    def _ensure_ca(self) -> None:
        if self.ca_cert.exists():
            return
        self.runtime.mkdir(parents=True, exist_ok=True)
        env = os.environ.copy()
        env["AGENT_ROUTER_RUNTIME"] = str(self.runtime)
        completed = subprocess.run(
            [str(ROOT / "scripts" / "gen-ca.sh")],
            cwd=str(ROOT),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        if completed.returncode != 0 or not self.ca_cert.exists():
            raise SupervisorError(
                "failed to generate project CA: " + (completed.stderr or completed.stdout)[-400:]
            )

    def _resolve_upstream(self, snapshot: Any) -> str:
        value = self.options.upstream.strip()
        if value == "none":
            return ""
        if value and value != "auto":
            if not value.startswith("http://"):
                raise SupervisorError("upstream must be an http:// proxy URL or auto/none")
            return value.rstrip("/")
        active = snapshot.active
        if int(active.get("HTTPEnable") or 0) and active.get("HTTPProxy") and active.get("HTTPPort"):
            host = str(active.get("HTTPProxy"))
            port = int(active.get("HTTPPort"))
            if host in ("127.0.0.1", "localhost") and port in (
                self.options.listen_port,
                self.options.mitm_port,
            ):
                raise SupervisorError("proxy loop: system upstream points at this router")
            return f"http://{host}:{port}"
        # PAC/auto-discovery cannot be converted into a fixed upstream.
        if int(active.get("ProxyAutoConfigEnable") or 0) or int(
            active.get("ProxyAutoDiscoveryEnable") or 0
        ):
            raise SupervisorError(
                "PAC/auto-discovery is active; specify --upstream explicitly"
            )
        return ""

    def _write_token(self) -> None:
        path = internal_token_file()
        self.token = secrets.token_urlsafe(32)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(self.token, encoding="utf-8")
        os.chmod(path, 0o600)

    def _state(self, phase: str, **extra: Any) -> dict[str, Any]:
        payload = {
            "version": 1,
            "updatedAt": time.time(),
            "phase": phase,
            "controlPid": os.getpid(),
            "runtime": str(self.runtime),
            "listenHost": self.options.listen_host,
            "listenPort": self.options.listen_port,
            "mitmPort": self.options.mitm_port,
            "gatewayPort": self.options.gateway_port,
            "controlPort": self.options.control_port,
            "socksPort": self.options.socks_port,
            "socksEnabled": self.options.socks_enabled,
            "upstream": self.upstream,
            "caCert": str(self.ca_cert),
            "tokenFile": str(internal_token_file()),
            "registryFile": str(self.registry.path),
            "policyFile": str(self.policy.path),
            "children": {
                name: {
                    "pid": child.pid,
                    "owned": child.owned,
                    "log": child.log,
                    "startTime": child.start_time,
                    "argv": child.argv,
                    "exitCode": child.exit_code,
                }
                for name, child in self.children.items()
            },
            **extra,
        }
        atomic_write_json(self.state_file, payload)
        return payload

    def _check_dependencies(self) -> None:
        """Fail fast on missing external programs before spawning anything."""
        if self.options.stub_services:
            return
        missing = []
        if shutil.which("mitmdump") is None:
            missing.append("mitmdump")
        if missing:
            raise SupervisorError("missing dependencies: " + ", ".join(missing))

    def _check_configuration(self) -> QioqioConfig:
        """Load and validate the persisted product config (schema version)."""
        config, notes = load_qioqio_config()
        self.config = config
        try:
            config.ports.validate()
        except ValueError as exc:
            raise SupervisorError(f"invalid config: {exc}") from exc
        for note in notes:
            self._log("supervisor", {"ts": time.time(), "event": "config_note", "note": note})
        return config

    def _recover_self_proxy_loop(self) -> None:
        """Auto-recover a crashed previous life whose system proxy still points
        at this router (NET-3).

        Without this, ``auto`` upstream resolution raises "proxy loop" and the
        daemon refuses to start — under launchd KeepAlive that becomes a
        restart loop requiring a manual ``routerctl recover --force``.  The
        proxy is only written back when the journal is stale (its owner is
        dead) and the current config is still ours; anything else keeps the
        conflict flow.
        """
        payload = self.journal.load() or {}
        if str(payload.get("phase") or "") not in ("applied", "active"):
            return
        try:
            active = self.manager.active()
        except SystemProxyError:
            return
        host = str(active.get("HTTPProxy") or "")
        port = int(active.get("HTTPPort") or 0)
        if host not in ("127.0.0.1", "localhost") or port not in (
            self.options.listen_port,
            self.options.mitm_port,
        ):
            return
        if not self.journal.is_stale():
            # A live owner is holding it; InstanceLock already refused us.
            return
        result = recover_journal(self.journal, self.manager, force=True, probe=False)
        self._log(
            "supervisor",
            {"ts": time.time(), "event": "startup_self_proxy_recovered", "result": result},
        )

    def start(self) -> dict[str, Any]:
        if self._started:
            return self._state("active")
        self._check_configuration()
        self._check_dependencies()
        ports_to_check = [self.options.listen_port, self.options.mitm_port, self.options.gateway_port]
        if self.options.socks_enabled:
            ports_to_check.append(self.options.socks_port)
        for port in ports_to_check:
            if not self._port_free(port):
                raise SupervisorError(f"port {port} is already in use")
        if not self.options.stub_services:
            self._ensure_ca()
        self._write_token()
        if self.options.stub_services:
            self.snapshot = None
            self.upstream = ""
        else:
            # Restore-before-read: if the last life crashed with the system
            # proxy still pointing at us, roll it back BEFORE deriving the
            # upstream from the live snapshot, or _resolve_upstream raises a
            # spurious proxy loop (NET-3).
            try:
                self._recover_self_proxy_loop()
            except Exception as exc:  # noqa: BLE001 - recovery failure must not crash start
                self._log(
                    "supervisor",
                    {"ts": time.time(), "event": "startup_self_proxy_recovery_failed", "error": str(exc)},
                )
            self.snapshot = self.manager.snapshot()
            self.upstream = self._resolve_upstream(self.snapshot)
        selected: list[str] = []

        try:
            self._start_gateway()
            self._start_mitm()
            self._start_frontend()
            # Stage 5 §D: the SOCKS5 entry must be up before any takeover can
            # point the system SOCKS setting at it.
            self._start_socks()
            if self.options.takeover:
                selected = self.takeover_transaction(start_watchdog=True)
            self._started = True
            return self._state(
                "active" if self.options.takeover else "services_only",
                selectedServices=selected,
            )
        except Exception:
            self._log("supervisor", {"ts": time.time(), "event": "start_failed"})
            self.stop(restore=True)
            raise

    def takeover_transaction(
        self,
        *,
        dry_run: bool = False,
        start_watchdog: bool = True,
        socks: bool | None = None,
    ) -> list[str]:
        """Explicit system-proxy takeover as a verifiable transaction.

        Flow (stage-1 task book §C; stage-5 §A/§D): fresh snapshot -> validate
        -> persist journal (atomic, fsync, 0600) -> apply -> verify -> active.
        Any failure rolls back the applied proxy write before raising.  The
        journal always exists before the first proxy write (ARCH §8).

        ``socks`` additionally points the system SOCKS setting at the SOCKS5
        frontend within the same transaction; it is refused unless the SOCKS5
        frontend is actually running, so the system SOCKS setting is never
        pointed at a dead port.
        """
        if not self._started and not dry_run:
            raise SupervisorError("services must be running before takeover")
        if socks is None:
            socks = self.options.takeover_socks
        socks_port: int | None = None
        if socks:
            if not dry_run and not self._child_alive("socks"):
                raise SupervisorError(
                    "SOCKS takeover requested but the SOCKS5 frontend is not "
                    "running; refusing to point the system SOCKS setting at a "
                    "dead port"
                )
            socks_port = self.options.socks_port
        snapshot = self.manager.snapshot()
        try:
            # Parses active + per-service config; also guards proxy loops.
            upstream = self._resolve_upstream(snapshot)
            if upstream and self.upstream and upstream != self.upstream:
                # Keep the upstream the services were started with.
                pass
            selected = self.manager.select_services(self.options.service_mode)
            if not selected:
                raise SupervisorError("no network service selected")
            if dry_run:
                return self.manager.apply_takeover(
                    self.options.listen_host,
                    self.options.listen_port,
                    services=selected,
                    dry_run=True,
                )
            self.journal.begin(
                snapshot,
                expected_port=self.options.listen_port,
                listen_host=self.options.listen_host,
                mitm_port=self.options.mitm_port,
                gateway_port=self.options.gateway_port,
                control_port=self.options.control_port,
                upstream=self.upstream,
                selected_services=selected,
                owner_pid=os.getpid(),
                socks_taken_over=socks,
                socks_port=socks_port or 0,
            )
            applied = False
            try:
                apply_kwargs: dict[str, Any] = {"snapshot": snapshot}
                if socks:
                    apply_kwargs["takeover_socks"] = True
                    apply_kwargs["socks_port"] = socks_port
                self.manager.apply_takeover(
                    self.options.listen_host,
                    self.options.listen_port,
                    services=selected,
                    **apply_kwargs,
                )
                applied = True
                self.journal.update("applied", appliedAt=time.time())
                verification = (
                    self.manager.verify_active(
                        self.options.listen_host, self.options.listen_port, socks_port
                    )
                    if socks_port is not None
                    else self.manager.verify_active(
                        self.options.listen_host, self.options.listen_port
                    )
                )
                if not verification.get("ok"):
                    raise SupervisorError("system proxy verification failed")
                if self.options.startup_probe and not self.options.stub_services:
                    self._probe_end_to_end()
                self.journal.update("active", verifiedAt=time.time())
            except Exception:
                # Roll back whatever was applied so the user's network is
                # never left pointing at a half-configured router.
                rollback_error: str | None = None
                if applied:
                    try:
                        if socks_port is not None:
                            self.manager.restore(
                                snapshot,
                                expected_port=self.options.listen_port,
                                socks_port=socks_port,
                            )
                        else:
                            self.manager.restore(
                                snapshot, expected_port=self.options.listen_port
                            )
                    except Exception as exc:  # noqa: BLE001
                        rollback_error = str(exc)
                self.journal.update(
                    "failed",
                    failedAt=time.time(),
                    rollbackError=rollback_error,
                )
                raise
            return selected
        except ExternalProxyChange as exc:
            self.journal.update("external_change", detectedAt=time.time(), error=str(exc))
            raise
        except SystemProxyError as exc:
            self._log(
                "supervisor",
                {"ts": time.time(), "event": "takeover_failed", "error": str(exc)},
            )
            raise SupervisorError(str(exc)) from exc

    def resolve_conflict(self, action: str, *, confirm: bool = False) -> dict[str, Any]:
        """Stage-5 §B: three explicit options after an external proxy change.

        * ``keep-user``     — keep the new settings and stop taking over;
        * ``retake``        — take over again on the basis of the new settings
          (the fresh snapshot becomes the new backup);
        * ``restore-backup``— put the old backup back; requires ``confirm``
          because it deliberately overwrites the user's current settings.
        """

        payload = self.journal.load() or {}
        phase = str(payload.get("phase") or "")
        if action == "keep-user":
            if phase != "external_change":
                if self._current_matches_applied(payload):
                    raise SupervisorError(
                        "no external proxy change detected; nothing to resolve"
                    )
                self.journal.update(
                    "external_change",
                    detectedAt=time.time(),
                    reason="keep_user_resolution_detected_change",
                )
            self.journal.update("external_change", resolvedAt=time.time(), resolution="keep_user")
            self._stop_child("watchdog")
            return {"resolution": "keep-user", "phase": "external_change"}
        if action == "retake":
            selected = self.takeover_transaction(start_watchdog=True)
            return {"resolution": "retake", "services": selected}
        if action == "restore-backup":
            if not confirm:
                raise SupervisorError(
                    "restore-backup overwrites the current proxy settings; "
                    "call again with confirm=true"
                )
            data = payload.get("snapshot")
            if not isinstance(data, dict):
                raise SupervisorError("no backup snapshot in the recovery journal")
            snapshot = snapshot_from_dict(data)
            # Deliberate overwrite: the user confirmed it.  No expected-port
            # guard — the current config is foreign by definition.
            self.manager.restore(snapshot)
            self.journal.update(
                "restored",
                restoredAt=time.time(),
                resolution="restore_backup",
                verification={"ok": self.manager.matches_snapshot(snapshot)},
            )
            return {"resolution": "restore-backup", "restored": True}
        raise ValueError(f"unknown conflict action: {action}")

    def _current_matches_applied(self, payload: dict[str, Any]) -> bool:
        """True when the live proxy config equals what this router applied."""
        checker = getattr(self.manager, "matches_applied", None)
        socks_port = (
            int(payload.get("socksPort") or 0) or None
            if payload.get("socksTakenOver")
            else None
        )
        if callable(checker):
            try:
                return bool(
                    checker(self.options.listen_host, self.options.listen_port, socks_port)
                )
            except SystemProxyError:
                return True
        try:
            return not self.manager.external_change(self.options.listen_port)
        except SystemProxyError:
            return True

    def restore_proxy(self) -> dict[str, Any]:
        """Restore the user's proxy configuration (reuses stop(restore=True))."""
        return self.stop(restore=True)

    def _start_gateway(self) -> None:
        port = self.options.gateway_port
        if self.options.stub_services:
            self._start_stub("gateway", port)
            return
        existing = gateway_health(f"http://127.0.0.1:{port}", timeout=1.0)
        if existing.get("ok"):
            try:
                body = existing.get("status")
            except Exception:
                body = None
            # A health 200 is enough; reuse rather than killing a user's process.
            self.children["gateway"] = Child("gateway", 0, owned=False, log="")
            return
        if not self._port_free(port):
            raise SupervisorError(f"gateway port {port} is in use")
        argv = [
            sys.executable,
            "-m",
            "gateway.mock_gateway",
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "--log",
            str(log_path("gateway.jsonl")),
            "--tool-mode",
            self.options.tool_mode,
            "--delay",
            str(self.options.delay),
        ]
        process = self._spawn("gateway", argv)
        if not self._wait_port(port, 10, process):
            raise SupervisorError("gateway failed to start")

    def _start_mitm(self) -> None:
        if self.options.stub_services:
            self._start_stub("mitm", self.options.mitm_port)
            return
        argv = [
            "mitmdump",
            "--set",
            f"confdir={self.runtime / 'mitmproxy'}",
            "--set",
            "connection_strategy=lazy",
            "--set",
            "allow_hosts=.*",
            "--set",
            "flow_detail=0",
            "--set",
            "termlog_verbosity=info",
            "--set",
            f"llm_gateway=http://127.0.0.1:{self.options.gateway_port}",
            "--set",
            "llm_capture_mode=system_proxy",
            "--set",
            "llm_require_process_scope=false",
            "--set",
            f"llm_registry_file={self.registry.path}",
            "--set",
            f"llm_policy_file={self.policy.path}",
            "--set",
            f"llm_internal_token_file={internal_token_file()}",
            "--set",
            "llm_require_internal_token=true",
            "--set",
            f"llm_log_file={log_path('addon.jsonl')}",
            "--set",
            "llm_log_metadata=true",
            "--set",
            "llm_websocket_enabled=true",
            "--set",
            f"llm_model_config_file={models_file()}",
            "--set",
            "llm_max_body=33554432",
        ]
        if self.upstream:
            argv += [
                "--mode",
                f"upstream:{self.upstream}",
                "--listen-host",
                "127.0.0.1",
                "--listen-port",
                str(self.options.mitm_port),
            ]
        else:
            argv += ["--mode", f"regular@127.0.0.1:{self.options.mitm_port}"]
        argv += ["-s", str(ROOT / "addons" / "llm_interceptor.py")]
        process = self._spawn("mitm", argv)
        if not self._wait_port(self.options.mitm_port, 20, process):
            log = Path(self.children["mitm"].log)
            tail = log.read_text(encoding="utf-8", errors="replace")[-800:] if log.exists() else ""
            raise SupervisorError("mitmproxy failed to start: " + tail)

    def _start_frontend(self) -> None:
        if self.options.stub_services:
            self._start_stub("frontend", self.options.listen_port)
            return
        argv = [
            sys.executable,
            "-m",
            "router.frontend",
            "--listen-host",
            "127.0.0.1",
            "--listen-port",
            str(self.options.listen_port),
            "--mitm-port",
            str(self.options.mitm_port),
            "--upstream",
            self.upstream,
            "--token-file",
            str(internal_token_file()),
            "--registry",
            str(self.registry.path),
            "--policy",
            str(self.policy.path),
            "--log",
            str(log_path("frontend.jsonl")),
            "--discovery",
            str(self.discovery.path),
            # Stage 2 task E: the frontend must know the other QioQio service
            # ports so it can reject proxy-loop CONNECT targets and refuse an
            # upstream that collides with them.
            "--reserved-ports",
            ",".join(
                str(port)
                for port in (self.options.gateway_port, self.options.control_port, self.options.socks_port)
            ),
        ]
        process = self._spawn("frontend", argv)
        if not self._wait_port(self.options.listen_port, 10, process):
            raise SupervisorError("frontend failed to start")

    def _start_socks(self) -> None:
        """Start the SOCKS5 frontend when ``ports.socksEnabled`` is set.

        Off by default (00-port-map.md §1); enabling it in config.json is the
        explicit decision to listen on 18083 (or the configured port).
        """
        if not self.options.socks_enabled:
            return
        port = self.options.socks_port
        if self.options.stub_services:
            self._start_stub("socks", port)
            return
        argv = [
            sys.executable,
            "-m",
            "router.socks5",
            "--listen-host",
            "127.0.0.1",
            "--listen-port",
            str(port),
            "--mitm-port",
            str(self.options.mitm_port),
            "--upstream",
            self.upstream,
            "--token-file",
            str(internal_token_file()),
            "--registry",
            str(self.registry.path),
            "--policy",
            str(self.policy.path),
            "--log",
            str(log_path("socks.jsonl")),
            "--discovery",
            str(self.discovery.path),
            # Loop protection: the SOCKS entry must never accept targets that
            # point back at the HTTP frontend, gateway, control API or itself.
            "--reserved-ports",
            ",".join(
                str(port_)
                for port_ in (self.options.listen_port, self.options.gateway_port, self.options.control_port)
            ),
        ]
        process = self._spawn("socks", argv)
        if not self._wait_port(port, 10, process):
            raise SupervisorError("socks5 frontend failed to start")

    def _start_watchdog(self) -> None:
        if self.options.stub_services:
            self._start_stub("watchdog", self._free_stub_port())
            return
        argv = [
            sys.executable,
            "-m",
            "router.recovery",
            "--owner-pid",
            str(os.getpid()),
            "--frontend-port",
            str(self.options.listen_port),
            "--gateway-port",
            str(self.options.gateway_port),
            "--upstream",
            self.upstream,
            "--interval",
            "2",
        ]
        self._spawn("watchdog", argv)

    def _probe_end_to_end(self) -> None:
        proxy = f"http://127.0.0.1:{self.options.listen_port}"
        # Non-LLM through the frontend (raw tunnel) must work.
        plain = http_probe(proxy=proxy, timeout=8.0)
        if not plain.get("ok"):
            raise SupervisorError(f"frontend egress probe failed: {plain.get('error')}")
        # LLM request must be rewritten to the local gateway and come back.
        try:
            import ssl
            import urllib.request

            body = json.dumps(
                {
                    "model": "gpt-4o-mini",
                    "stream": False,
                    "messages": [{"role": "user", "content": "agent-router startup probe"}],
                }
            ).encode()
            request = urllib.request.Request(
                "https://api.openai.com/v1/chat/completions",
                data=body,
                headers={
                    "Content-Type": "application/json",
                    "Authorization": "Bearer startup-probe",
                    "User-Agent": "agent-router-probe",
                },
            )
            context = ssl.create_default_context(cafile=str(self.ca_cert))
            opener = urllib.request.build_opener(
                urllib.request.ProxyHandler({"http": proxy, "https": proxy}),
                urllib.request.HTTPSHandler(context=context),
            )
            with opener.open(request, timeout=15) as response:
                data = response.read(8192).decode("utf-8", "replace")
                if "AGENT_ROUTER_MOCK_OK" not in data:
                    raise SupervisorError("gateway probe did not return the mock marker")
        except SupervisorError:
            raise
        except Exception as exc:  # noqa: BLE001
            raise SupervisorError(f"LLM gateway probe failed: {exc}") from exc

    def _adopt_restarted_children(self) -> None:
        """Adopt components the watchdog restarted (NET-1).

        The in-memory Child for a crashed component holds the OLD dead pid;
        the state file records the newer live pid (Watchdog._spawn_component
        writes it back).  Without adoption, stop() would only pop the dead
        entry and leave the restarted frontend/gateway running as an orphan
        holding the service port.
        """
        state = read_json(self.state_file, {}) or {}
        recorded_owner = state.get("controlPid")
        if recorded_owner is not None and int(recorded_owner or 0) != os.getpid():
            return  # state belongs to another daemon instance
        children = state.get("children") or {}
        for name in ("frontend", "mitm", "gateway", "socks"):
            record = children.get(name) or {}
            pid = int(record.get("pid") or 0)
            child = self.children.get(name)
            if not pid or child is None:
                continue
            if pid == child.pid:
                continue
            if child.process is not None and child.process.poll() is None:
                continue  # our own child is still running
            if not pid_alive(pid):
                continue
            recorded_start = record.get("startTime")
            actual = process_started_at(pid)
            if recorded_start and actual and abs(float(recorded_start) - actual) > 2:
                continue  # PID reuse: not our restarted child
            if any(str(a) == "__stub__" for a in (record.get("argv") or [])):
                continue
            self.children[name] = Child(
                name=name,
                pid=pid,
                owned=True,
                log=str(record.get("log") or ""),
                start_time=recorded_start if isinstance(recorded_start, (int, float)) else None,
                process=None,
                argv=[str(a) for a in (record.get("argv") or [])],
            )
            self._log(
                "supervisor",
                {"ts": time.time(), "event": "adopted_restarted_child", "name": name, "pid": pid},
            )

    def stop(self, restore: bool = True) -> dict[str, Any]:
        # Pick up watchdog-restarted components before tearing anything down.
        try:
            self._adopt_restarted_children()
        except Exception:  # noqa: BLE001 - adoption must never block stopping
            pass
        payload = self.journal.load() or {}
        if not self.options.takeover and payload.get("phase") not in (
            "prepared",
            "applied",
            "active",
            "stopping",
        ):
            # Services-only run and no takeover transaction ever applied:
            # nothing to restore, just stop the children.
            for name in ("frontend", "mitm", "gateway", "watchdog", "socks"):
                self._stop_child(name)
            self._started = False
            return self._state("stopped")
        if payload.get("phase") == "external_change":
            # The user or another program owns the proxy now.  Stop our
            # processes but never write the proxy back.
            restore = False
        socks_port: int | None = None
        if payload.get("socksTakenOver"):
            candidate = int(payload.get("socksPort") or 0)
            socks_port = candidate or None
        was_taken_over = payload.get("phase") in ("applied", "active")
        # Stage-5 §B: auto-restore only while the current configuration still
        # equals the last applied takeover.  Anything else is a foreign
        # change and goes through the conflict flow instead of a write.
        if restore and was_taken_over and not self._current_matches_applied(payload):
            restore = False
            result_conflict = True
            self.journal.update(
                "external_change",
                detectedAt=time.time(),
                reason="current_config_differs_from_last_applied",
            )
            self._log(
                "supervisor",
                {"ts": time.time(), "event": "external_change_on_stop"},
            )
        else:
            result_conflict = False
        if payload.get("phase") in ("active", "applied", "prepared") and not result_conflict:
            self.journal.update("stopping", stoppingAt=time.time())
        self._stop_child("watchdog")
        result: dict[str, Any] = {"restored": False}
        if result_conflict:
            result["conflict"] = True
        # The journal snapshot is the authoritative rollback source; prefer it
        # over the in-memory snapshot when both exist.
        restore_snapshot = self.snapshot
        if payload.get("snapshot"):
            try:
                restore_snapshot = snapshot_from_dict(payload["snapshot"])
            except (TypeError, ValueError):
                pass
        if restore and restore_snapshot is not None:
            try:
                restore_kwargs: dict[str, Any] = {
                    "expected_port": self.options.listen_port
                    if payload.get("phase") in ("applied", "active")
                    else None,
                }
                if socks_port is not None:
                    restore_kwargs["socks_port"] = socks_port
                self.manager.restore(restore_snapshot, **restore_kwargs)
                result["restored"] = self.manager.matches_snapshot(restore_snapshot)
                if result["restored"]:
                    self.journal.update("restored", restoredAt=time.time())
                    from router.health import check_network

                    result["network"] = check_network(upstream=self.upstream, timeout=4.0)
            except ExternalProxyChange as exc:
                # Stage-5 §B: the applied config was changed by someone else
                # between the check above and the write.  Enter the conflict
                # flow; never overwrite.
                result["conflict"] = True
                result["restore_error"] = str(exc)
                self.journal.update(
                    "external_change", detectedAt=time.time(), error=str(exc)
                )
                self._log(
                    "supervisor",
                    {"ts": time.time(), "event": "restore_conflict", "error": str(exc)},
                )
            except Exception as exc:  # noqa: BLE001
                result["restore_error"] = str(exc)
                self._log("supervisor", {"ts": time.time(), "event": "restore_error", "error": str(exc)})
        # If the System Proxy still points at our frontend, killing it would
        # break the user's network.  Keep the frontend alive for a retry.
        keep_frontend = bool(
            was_taken_over
            and not result.get("restored")
            and self.manager.is_ours(self.options.listen_port)
        )
        # Same rule for the SOCKS entry while the system SOCKS setting still
        # points at it (stage-5 §D).
        keep_socks = bool(
            socks_port is not None
            and not result.get("restored")
            and self._socks_points_at_us(socks_port)
        )
        for name in ("mitm", "gateway", "watchdog"):
            self._stop_child(name)
        if not keep_socks:
            self._stop_child("socks")
        if not keep_frontend:
            self._stop_child("frontend")
        self._started = False
        state = self._state("restored" if result.get("restored") else "failed", **result)
        return state

    def _socks_points_at_us(self, socks_port: int) -> bool:
        try:
            active = self.manager.active()
        except SystemProxyError:
            return False
        return (
            bool(active.get("SOCKSEnable"))
            and str(active.get("SOCKSProxy")) == "127.0.0.1"
            and int(active.get("SOCKSPort") or 0) == socks_port
        )

    def runtime_status(self) -> dict[str, Any]:
        """Canonical RuntimeStatus (docs/implementation/00-api-contract.md §1.1).

        Gateway / System Proxy / Upstream / Internet / Watchdog are reported
        as independent dimensions.  A Provider 429 or request-level 5xx never
        affects these; they only reflect network/process/configuration state.
        """
        journal = self.journal.load() or {}
        state_doc = read_json(self.state_file, {}) or {}
        phase = str(journal.get("phase") or state_doc.get("phase") or "stopped")

        def child_info(name: str) -> dict[str, Any]:
            child = self.children.get(name)
            if child is None:
                return {"state": "down"}
            alive = bool(
                stub.alive() if (stub := self.stub_servers.get(name)) else (
                    (child.process.poll() is None) if child.process is not None else pid_alive(child.pid)
                )
            )
            info = {
                "state": "ok" if alive else "down",
                "port": getattr(self.options, f"{name}_port", None)
                if name != "frontend"
                else self.options.listen_port,
                "pid": child.pid,
                "startTime": child.start_time,
                "exitCode": child.exit_code,
                "log": child.log,
            }
            if not alive and child.exit_code is None:
                info["exitCode"] = (
                    child.process.returncode if child.process is not None else None
                )
            return info

        frontend = child_info("frontend")
        frontend["port"] = self.options.listen_port
        mitm = child_info("mitm")
        mitm["port"] = self.options.mitm_port
        gateway = child_info("gateway")
        gateway["port"] = self.options.gateway_port
        # Stage 5: the SOCKS5 entry reports its own health; it stays
        # "disabled" unless the user enabled it in PortsConfig.
        if self.options.socks_enabled:
            socks = child_info("socks")
            socks["port"] = self.options.socks_port
        else:
            socks = {"state": "disabled", "port": self.options.socks_port}

        system_proxy: dict[str, Any] = {"state": "disabled", "services": []}
        if phase in ("applied", "active"):
            try:
                verification = self.manager.verify_active(
                    self.options.listen_host, self.options.listen_port
                )
                system_proxy["state"] = "ok" if verification.get("ok") else "degraded"
                system_proxy["services"] = list(journal.get("selectedServices") or [])
            except SystemProxyError as exc:
                system_proxy["state"] = "degraded"
                system_proxy["detail"] = str(exc)[:200]
        elif phase == "external_change":
            system_proxy["state"] = "degraded"
            system_proxy["externalChange"] = True
            system_proxy["services"] = list(journal.get("selectedServices") or [])

        try:
            network = check_network(upstream=self.upstream, timeout=2.0)
        except OSError:
            network = {}
        upstream_state = "degraded"
        if not self.upstream:
            upstream_state = "ok" if network.get("direct_reachable") else "degraded"
        elif network.get("upstream_reachable") is True:
            upstream_state = "ok"
        elif network.get("upstream_reachable") is False:
            upstream_state = "down"
        internet_state = "ok" if network.get("internet_reachable") else "down"

        watchdog_child = self.children.get("watchdog")
        watchdog_state = "disabled"
        if watchdog_child is not None:
            watchdog_alive = (
                self.stub_servers.get("watchdog") is not None
                or (watchdog_child.process.poll() is None if watchdog_child.process is not None else pid_alive(watchdog_child.pid))
            )
            watchdog_state = "ok" if watchdog_alive else "down"

        return {
            "contractVersion": 1,
            "gateway": gateway,
            "frontend": frontend,
            "socks": socks,
            "mitm": mitm,
            "systemProxy": system_proxy,
            "upstream": {"state": upstream_state, "url": self.upstream or None},
            "internet": {"state": internet_state},
            "watchdog": {"state": watchdog_state, "pid": watchdog_child.pid if watchdog_child else None},
            "phase": phase if phase else "stopped",
        }

    def doctor(self) -> dict[str, Any]:
        """Pre-flight checks: ports, dependencies, config schema, permissions,
        existing instance, journal staleness and network reachability."""
        checks: list[dict[str, Any]] = []

        def add(check_id: str, ok: bool, detail: str, *, critical: bool = True) -> None:
            checks.append(
                {
                    "id": check_id,
                    "ok": ok,
                    "level": "ok" if ok else ("error" if critical else "warn"),
                    "detail": detail[:400],
                }
            )

        # 1. configuration schema
        try:
            config, notes = load_qioqio_config()
            config.ports.validate()
            add("config_schema", True, "; ".join(notes) or "schema valid")
        except (ValueError, OSError) as exc:
            config = None
            add("config_schema", False, str(exc))
        # 2. dependencies
        missing = [
            name
            for name in ("mitmdump", "networksetup")
            if shutil.which(name) is None
        ]
        add("dependencies", not missing, "missing: " + ", ".join(missing) if missing else "mitmdump, networksetup present")
        # 3. port availability
        occupied = []
        port_labels = [
            ("listen_port", "frontend"),
            ("mitm_port", "mitm"),
            ("gateway_port", "gateway"),
            ("control_port", "control"),
        ]
        if self.options.socks_enabled:
            port_labels.append(("socks_port", "socks"))
        for attr, label in port_labels:
            port = getattr(self.options, attr)
            if not self._port_free(port):
                child = self.children.get(label)
                ours = child is not None and (child.process is None or child.process.poll() is None)
                if not ours:
                    occupied.append(f"{label}:{port}")
        add("ports_free", not occupied, "in use by foreign process: " + ", ".join(occupied) if occupied else "all service ports free")
        # 4. permissions / runtime layout
        try:
            probe = self.runtime / "state" / ".doctor-probe"
            probe.parent.mkdir(parents=True, exist_ok=True)
            probe.write_text("ok", encoding="utf-8")
            probe.unlink()
            add("runtime_permissions", True, f"{self.runtime} writable")
        except OSError as exc:
            add("runtime_permissions", False, str(exc))
        # 5. CA material (project-local, never installed)
        add(
            "ca_cert",
            self.ca_cert.exists(),
            str(self.ca_cert) if self.ca_cert.exists() else "will be generated on first services start",
            critical=False,
        )
        # 6. existing instance
        lock = InstanceLock()
        holder = lock.holder()
        add(
            "single_instance",
            holder is None or holder.get("pid") == os.getpid(),
            f"running pid={holder.get('pid')}" if holder else "no other instance",
        )
        # 7. journal staleness
        journal_payload = self.journal.load()
        if journal_payload is None:
            add("recovery_journal", True, "no journal", critical=False)
        else:
            stale = self.journal.is_stale()
            add(
                "recovery_journal",
                not stale,
                f"phase={journal_payload.get('phase')} stale={stale}",
                critical=stale and journal_payload.get("phase") in ("applied", "active"),
            )
        # 8. system proxy dictionary (read-only)
        if not self.manager.helper.exists():
            add(
                "system_proxy_readable",
                True,
                "scproxy helper not built yet; system proxy read skipped",
                critical=False,
            )
        else:
            try:
                active = self.manager.active()
                add(
                    "system_proxy_readable",
                    True,
                    f"http={active.get('HTTPProxy')}:{active.get('HTTPPort')} https={active.get('HTTPSProxy')}:{active.get('HTTPSPort')}",
                )
            except SystemProxyError as exc:
                add("system_proxy_readable", False, str(exc), critical=False)
        # 9. network probes
        network = check_network(upstream=self.upstream, timeout=3.0)
        add(
            "upstream_reachable",
            network.get("upstream_reachable") in (True, None),
            f"upstream={self.upstream or 'direct'} reachable={network.get('upstream_reachable')}",
            critical=False,
        )
        add(
            "internet_reachable",
            bool(network.get("internet_reachable")),
            f"internet reachable={network.get('internet_reachable')}",
            critical=False,
        )
        ok = all(item["ok"] for item in checks if item["level"] == "error")
        return {"ok": ok, "checkedAt": time.time(), "checks": checks}

    def status(self) -> dict[str, Any]:
        state = read_json(self.state_file, {}) or {}
        active = {}
        # Only read the system proxy dictionary when the scproxy helper is
        # already built; a health check must never kick off a swiftc compile.
        if self.manager.helper.exists():
            try:
                active = self.manager.active()
            except SystemProxyError:
                active = {}
        children = {}
        for name, child in self.children.items():
            if child.process is not None and child.process.poll() is not None:
                child.exit_code = child.process.returncode
            alive = bool(
                self.stub_servers.get(name) is not None
                or (child.process.poll() is None if child.process is not None else pid_alive(child.pid))
            )
            children[name] = {
                "pid": child.pid,
                "alive": alive,
                "exitCode": child.exit_code,
                "startTime": child.start_time,
                "log": child.log,
            }
        health = {
            "frontend": tcp_check("127.0.0.1", self.options.listen_port, 1.0),
            "mitm": tcp_check("127.0.0.1", self.options.mitm_port, 1.0),
            "gateway": gateway_health(f"http://127.0.0.1:{self.options.gateway_port}").get("ok"),
        }
        from router.health import check_network

        network = check_network(upstream=self.upstream, timeout=3.0)
        return {
            "state": state,
            "children": children,
            "activeProxy": active,
            "health": health,
            "network": network,
            "upstream": self.upstream,
            "journal": self.journal.load(),
            "runtime": self.runtime_status(),
            "contractVersion": 1,
        }
