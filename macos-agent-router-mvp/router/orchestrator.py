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
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

from router.config import (
    ROOT,
    atomic_write_json,
    ensure_runtime,
    internal_token_file,
    log_path,
    policy_file,
    endpoints_file,
    read_json,
    router_state_file,
    runtime_dir,
)
from router.discovery import DiscoveryStore
from router.endpoints import EndpointRegistry
from router.health import gateway_health, http_probe, tcp_check
from router.model_selection import models_file
from router.policy import BypassPolicy
from router.recovery import RecoveryJournal, pid_alive
from router.system_proxy import SystemProxyError, SystemProxyManager


class SupervisorError(RuntimeError):
    pass


@dataclass
class RouterOptions:
    listen_host: str = "127.0.0.1"
    listen_port: int = 18080
    mitm_port: int = 18081
    gateway_port: int = 8787
    control_port: int = 18082
    upstream: str = "auto"
    service_mode: str = "active"
    tool_mode: str = "off"
    delay: float = 0.02
    takeover: bool = True
    startup_probe: bool = True


@dataclass
class Child:
    name: str
    pid: int
    owned: bool = True
    log: str = ""
    start_time: float | None = None
    process: subprocess.Popen | None = None


class RouterSupervisor:
    def __init__(self, options: RouterOptions):
        self.options = options
        self.runtime = ensure_runtime()
        self.state_file = router_state_file()
        self.journal = RecoveryJournal()
        self.manager = SystemProxyManager()
        self.children: dict[str, Child] = {}
        self.snapshot = None
        self.upstream = ""
        self.token = ""
        self.ca_cert = self.runtime / "mitmproxy" / "mitmproxy-ca-cert.pem"
        self.registry = EndpointRegistry(endpoints_file())
        self.policy = BypassPolicy(policy_file())
        self.discovery = DiscoveryStore()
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
        )
        return process

    def _stop_child(self, name: str, timeout: float = 5.0) -> None:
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
                }
                for name, child in self.children.items()
            },
            **extra,
        }
        atomic_write_json(self.state_file, payload)
        return payload

    def start(self) -> dict[str, Any]:
        if self._started:
            return self._state("active")
        for port in (self.options.listen_port, self.options.mitm_port, self.options.gateway_port):
            if not self._port_free(port):
                raise SupervisorError(f"port {port} is already in use")
        self._ensure_ca()
        self._write_token()
        self.snapshot = self.manager.snapshot()
        self.upstream = self._resolve_upstream(self.snapshot)
        selected = self.manager.select_services(self.options.service_mode) if self.options.takeover else []

        if self.options.takeover:
            if not selected:
                raise SupervisorError("no network service selected")
            # Journal must exist before any proxy write.
            self.journal.begin(
                self.snapshot,
                expected_port=self.options.listen_port,
                listen_host=self.options.listen_host,
                mitm_port=self.options.mitm_port,
                gateway_port=self.options.gateway_port,
                control_port=self.options.control_port,
                upstream=self.upstream,
                selected_services=selected,
                owner_pid=os.getpid(),
            )

        try:
            self._start_gateway()
            self._start_mitm()
            self._start_frontend()
            if self.options.takeover:
                self._start_watchdog()
                self.manager.apply_takeover(
                    self.options.listen_host,
                    self.options.listen_port,
                    services=selected,
                )
                self.journal.update("applied", appliedAt=time.time())
                verification = self.manager.verify_active(
                    self.options.listen_host, self.options.listen_port
                )
                if not verification.get("ok"):
                    raise SupervisorError("system proxy verification failed")
                if self.options.startup_probe:
                    self._probe_end_to_end()
                self.journal.update("active", verifiedAt=time.time())
            self._started = True
            return self._state(
                "active" if self.options.takeover else "services_only",
                selectedServices=selected,
            )
        except Exception:
            self._log("supervisor", {"ts": time.time(), "event": "start_failed"})
            self.stop(restore=True)
            raise

    def _start_gateway(self) -> None:
        port = self.options.gateway_port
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
        ]
        process = self._spawn("frontend", argv)
        if not self._wait_port(self.options.listen_port, 10, process):
            raise SupervisorError("frontend failed to start")

    def _start_watchdog(self) -> None:
        argv = [
            sys.executable,
            "-m",
            "router.recovery",
            "--owner-pid",
            str(os.getpid()),
            "--frontend-port",
            str(self.options.listen_port),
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

    def stop(self, restore: bool = True) -> dict[str, Any]:
        if not self.options.takeover:
            for name in ("frontend", "mitm", "gateway", "watchdog"):
                self._stop_child(name)
            self._started = False
            return self._state("stopped")
        payload = self.journal.load() or {}
        if payload.get("phase") == "external_change":
            # The user or another program owns the proxy now.  Stop our
            # processes but never write the proxy back.
            restore = False
        if payload.get("phase") in ("active", "applied", "prepared"):
            self.journal.update("stopping", stoppingAt=time.time())
        self._stop_child("watchdog")
        result: dict[str, Any] = {"restored": False}
        was_taken_over = payload.get("phase") in ("applied", "active")
        if restore and self.snapshot is not None:
            try:
                self.manager.restore(
                    self.snapshot,
                    expected_port=self.options.listen_port
                    if payload.get("phase") in ("applied", "active")
                    else None,
                )
                result["restored"] = self.manager.matches_snapshot(self.snapshot)
                if result["restored"]:
                    self.journal.update("restored", restoredAt=time.time())
                    from router.health import check_network

                    result["network"] = check_network(upstream=self.upstream, timeout=4.0)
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
        for name in ("mitm", "gateway", "watchdog"):
            self._stop_child(name)
        if not keep_frontend:
            self._stop_child("frontend")
        self._started = False
        state = self._state("restored" if result.get("restored") else "failed", **result)
        return state

    def status(self) -> dict[str, Any]:
        state = read_json(self.state_file, {}) or {}
        active = {}
        try:
            active = self.manager.active()
        except SystemProxyError:
            active = {}
        children = {
            name: {"pid": child.pid, "alive": pid_alive(child.pid)}
            for name, child in self.children.items()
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
        }
